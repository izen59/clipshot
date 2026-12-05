mod ui;

use std::cell::RefCell;
use std::collections::HashSet;
use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use gtk::prelude::*;
use tokio::sync::mpsc;

use clipshot::db::{Db, ReindexItem};
use clipshot::dbus::{self, AppHandle};
use clipshot::infer::Infer;
use clipshot::paths::Paths;
use clipshot::{infer, ocr};

fn main() -> Result<()> {
    let args = Args::parse()?;
    configure_onnxruntime();
    let paths = Paths::from_env()?;

    match args {
        Args::Doctor => doctor(&paths),
        Args::Version => {
            println!("clipshot {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Args::Help => {
            print_help();
            Ok(())
        }
        Args::Backfill => backfill(paths),
        Args::Show => show_or_run(paths),
        Args::Run { hidden } => run(paths, hidden),
    }
}

/// Open the history window. If the resident service is already running, ask it
/// over D-Bus; otherwise start normally with the window visible.
fn show_or_run(paths: Paths) -> Result<()> {
    if show_running().is_ok() {
        return Ok(());
    }
    run(paths, false)
}

fn show_running() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("creating activation runtime")?;

    runtime.block_on(async {
        let connection = zbus::connection::Builder::session()?
            .method_timeout(std::time::Duration::from_secs(2))
            .build()
            .await?;
        let proxy = zbus::Proxy::new(
            &connection,
            clipshot::APP_ID,
            clipshot::APP_PATH,
            clipshot::APP_IFACE,
        )
        .await?;
        let _: () = proxy.call("ShowHistory", &()).await?;
        Ok(())
    })
}

fn run(paths: Paths, start_hidden: bool) -> Result<()> {
    paths.ensure()?;
    let config = clipshot::secrets::load_config(&paths.config_path)?;
    let idle_minutes = config.llama_idle_minutes;
    let filter = Arc::new(clipshot::secrets::SecretFilter::new(&config)?);
    let db = Arc::new(Db::open(&paths.db_path)?);
    let paths = Arc::new(paths);
    let infer = Arc::new(Infer::new((*paths).clone()));
    infer.set_idle_minutes(idle_minutes);

    let (tx, rx) = mpsc::unbounded_channel();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("creating tokio runtime")?;
    let handle = AppHandle::new(
        tx,
        db,
        paths,
        filter,
        infer.clone(),
        runtime.handle().clone(),
    );
    handle.start_idle_monitor();

    let connection = runtime.block_on(dbus::serve(handle.clone()))?;
    runtime.spawn(async move {
        // Keeping the connection alive keeps the exported object and bus name alive.
        let _connection = connection;
        std::future::pending::<()>().await;
    });

    let app = adw::Application::builder()
        .application_id(clipshot::APP_ID)
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();

    let receiver = RefCell::new(Some(rx));
    app.connect_activate(move |app| {
        // The hold must outlive this closure. The process is a resident service;
        // leaking one guard for its lifetime is intentional.
        std::mem::forget(app.hold());
        if let Some(receiver) = receiver.borrow_mut().take() {
            ui::build(app, receiver, handle.clone(), start_hidden);
        }
    });

    // Pass only the program name: our own CLI flags were parsed above and must
    // not be handled by GApplication (it rejects unknown options like --hidden).
    app.run_with_args(&["clipshot"]);

    // GApplication returned: stop the embedding child while the runtime is
    // still alive so a graceful Quit does not leave llama-server running.
    runtime.block_on(async {
        infer.stop().await;
    });
    Ok(())
}

#[derive(Debug)]
enum Args {
    Run { hidden: bool },
    Show,
    Doctor,
    Backfill,
    Version,
    Help,
}

impl Args {
    fn parse() -> Result<Self> {
        let mut hidden = false;
        let mut show = false;
        let mut doctor = false;
        let mut backfill = false;
        let mut version = false;
        let mut help = false;

        for arg in env::args().skip(1) {
            match arg.as_str() {
                "--hidden" => hidden = true,
                "--show" => show = true,
                "--doctor" => doctor = true,
                "--backfill" => backfill = true,
                "--version" | "-V" => version = true,
                "--help" | "-h" => help = true,
                other => bail!("unknown argument: {other} (try --help)"),
            }
        }

        if help {
            Ok(Self::Help)
        } else if version {
            Ok(Self::Version)
        } else if doctor {
            Ok(Self::Doctor)
        } else if backfill {
            Ok(Self::Backfill)
        } else if show {
            Ok(Self::Show)
        } else {
            Ok(Self::Run { hidden })
        }
    }
}

fn print_help() {
    println!(
        "clipshot {}\n\nUsage: clipshot [OPTIONS]\n\nOptions:\n  --hidden      Start resident without presenting the window\n  --show        Show the history window, starting the app if needed\n  --doctor      Print detected versions, models and runtime status\n  --backfill    Embed missing text/image vectors for existing rows\n  --version     Print version\n  --help        Show this help",
        env!("CARGO_PKG_VERSION")
    );
}

fn backfill(paths: Paths) -> Result<()> {
    paths.ensure()?;
    let status = infer::status(&paths);
    if !status.ready {
        bail!(
            "backfill needs llama-server and the embedding model; run scripts/fetch-llama.sh and ./scripts/fetch-models.sh"
        );
    }

    let db = Db::open(&paths.db_path)?;
    let infer = Infer::new(paths);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("creating tokio runtime")?;

    runtime.block_on(async {
        let result: Result<()> = async {
            let mut attempted = HashSet::new();
            let mut total = 0usize;
            let mut failed = 0usize;

            loop {
                let pending = db.missing_vector_items(32)?;
                let next: Vec<ReindexItem> = pending
                    .into_iter()
                    .filter(|item| attempted.insert(item.id))
                    .collect();
                if next.is_empty() {
                    break;
                }

                for item in next {
                    match embed_backfill_item(&infer, &item).await {
                        Ok(vector) => {
                            db.set_vector(item.id, &vector)?;
                            total += 1;
                            if total % 25 == 0 {
                                println!("embedded {total} item(s)…");
                            }
                        }
                        Err(error) => {
                            eprintln!("clipshot: backfill item {} failed: {error}", item.id);
                            failed += 1;
                        }
                    }
                }
            }

            println!("backfill complete: {total} item(s), {failed} failed");
            Ok(())
        }
        .await;

        // Stop the child before the runtime is dropped; otherwise the process
        // can outlive this one and keep the model loaded.
        infer.stop().await;
        result
    })
}

async fn embed_backfill_item(infer: &Infer, item: &ReindexItem) -> Result<Vec<f32>> {
    if item.kind == "image" {
        if let Some(path) = item.path.as_deref() {
            match std::fs::read(path) {
                Ok(bytes) => match infer.embed_image(&bytes, image_mime(path)).await {
                    Ok(vector) => return Ok(vector),
                    Err(error) => eprintln!(
                        "clipshot: backfill image {} embedding failed ({error}); using OCR text",
                        item.id
                    ),
                },
                Err(error) => eprintln!(
                    "clipshot: backfill could not read image {} ({error}); using OCR text",
                    item.id
                ),
            }
        }
    }

    let text = item
        .text
        .as_deref()
        .context("item has no text or readable image file")?;
    infer.embed_document(text).await
}

fn image_mime(path: &str) -> &'static str {
    let extension = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase());
    match extension.as_deref() {
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        _ => "image/png",
    }
}

fn doctor(paths: &Paths) -> Result<()> {
    println!("clipshot {}", env!("CARGO_PKG_VERSION"));
    println!("os: {}", os_pretty_name());
    println!(
        "session: {} / {}",
        env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".into()),
        env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| "unknown".into())
    );
    println!(
        "wayland display: {}",
        env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "unset".into())
    );
    println!(
        "gtk: {}.{}.{}",
        gtk::major_version(),
        gtk::minor_version(),
        gtk::micro_version()
    );

    // libadwaita asserts that GTK is initialized before its version functions.
    if gtk::init().is_ok() {
        println!(
            "libadwaita: {}.{}.{}",
            adw::major_version(),
            adw::minor_version(),
            adw::micro_version()
        );
    } else {
        println!("libadwaita: unknown (GTK could not initialize; no display?)");
    }
    println!(
        "gnome-shell: {}",
        command_line("gnome-shell", &["--version"])
    );

    let shell_version = Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.gnome.Shell",
            "--object-path",
            "/org/gnome/Shell",
            "--method",
            "org.freedesktop.DBus.Properties.Get",
            "org.gnome.Shell",
            "ShellVersion",
        ])
        .output();
    match shell_version {
        Ok(output) if output.status.success() => {
            println!(
                "gnome-shell dbus: {}",
                String::from_utf8_lossy(&output.stdout).trim()
            );
        }
        _ => println!("gnome-shell dbus: unavailable"),
    }

    let ort = env::var("ORT_DYLIB_PATH").unwrap_or_else(|_| "auto".into());
    println!("onnxruntime: {ort}");

    let ocr = ocr::status(paths);
    println!(
        "ocr models: {} ({}, {}, {})",
        yes_no(ocr.ready),
        ocr.det.display(),
        ocr.rec.display(),
        ocr.dict.display()
    );

    let llama = infer::status(paths);
    println!(
        "llama-server: {} (embedder: {}, image projector: {})",
        llama
            .binary
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "missing".into()),
        llama.embedder.display(),
        if llama.image_ready {
            llama.mmproj.display().to_string()
        } else {
            "missing".into()
        }
    );

    let extension = extension_dir().join("metadata.json");
    println!(
        "extension: {} ({})",
        yes_no(extension.is_file()),
        extension.display()
    );
    println!("database: {}", paths.db_path.display());

    Ok(())
}

fn configure_onnxruntime() {
    if env::var_os("ORT_DYLIB_PATH").is_some() {
        return;
    }

    for candidate in [
        "/usr/lib/x86_64-linux-gnu/libonnxruntime.so.1.23",
        "/usr/lib/libonnxruntime.so",
    ] {
        if Path::new(candidate).is_file() {
            env::set_var("ORT_DYLIB_PATH", candidate);
            return;
        }
    }
}

fn os_pretty_name() -> String {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("PRETTY_NAME=").map(str::to_owned))
        })
        .map(|name| name.trim_matches('"').to_owned())
        .unwrap_or_else(|| "unknown".into())
}

fn command_line(program: &str, args: &[&str]) -> String {
    match Command::new(program).args(args).output() {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        }
        _ => format!("{program}: unavailable"),
    }
}

fn extension_dir() -> PathBuf {
    let data = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from(".local/share"));

    data.join("gnome-shell/extensions").join(clipshot::EXT_UUID)
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "ok"
    } else {
        "missing"
    }
}
