//! Dev-only VLM quality and latency probe.
//!
//! Usage:
//!   cargo run --no-default-features --example vlm_probe -- --dir DIR
//!   cargo run --no-default-features --example vlm_probe -- IMAGE [IMAGE...]
//!   ... --actions markdown,code,describe
//!
//! The probe prints model output to the terminal on purpose: this is a manual
//! evaluation tool for local fixtures, not the resident app. The app itself
//! must never log image or OCR content.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use clipshot::paths::Paths;
use clipshot::vlm::{self, ImageAction, Vlm};

fn main() -> anyhow::Result<()> {
    let mut images = Vec::new();
    let mut dir = None;
    let mut explicit_actions: Option<Vec<ImageAction>> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dir" => dir = args.next().map(PathBuf::from),
            "--actions" => {
                let value = args.next().unwrap_or_default();
                let parsed: Vec<ImageAction> = value.split(',').filter_map(parse_action).collect();
                if parsed.is_empty() {
                    anyhow::bail!("--actions needs at least one known action");
                }
                explicit_actions = Some(parsed);
            }
            "-h" | "--help" => {
                println!(
                    "usage: vlm_probe [--dir DIR] [--actions a,b,c] [IMAGE...]\n\n\
                     actions: markdown, code, latex, csv, json, translate, describe, read"
                );
                return Ok(());
            }
            other if other.starts_with('-') => {
                anyhow::bail!("unknown argument: {other}");
            }
            other => images.push(PathBuf::from(other)),
        }
    }

    if let Some(dir) = dir {
        images.extend(collect_images(&dir)?);
    }
    images.sort();
    images.dedup();
    if images.is_empty() {
        anyhow::bail!("no images; pass IMAGE paths or --dir DIR");
    }

    let paths = Paths::from_env()?;
    paths.ensure()?;
    let status = vlm::status(&paths);
    if !status.ready {
        eprintln!("VLM is not ready.");
        eprintln!("  binary: {:?}", status.binary);
        eprintln!(
            "  model:  {} ({})",
            status.model.display(),
            exists(&status.model)
        );
        eprintln!(
            "  mmproj: {} ({})",
            status.mmproj.display(),
            exists(&status.mmproj)
        );
        eprintln!("Run: ./scripts/fetch-models.sh --vlm");
        std::process::exit(1);
    }
    eprintln!("binary: {}", status.binary.as_ref().unwrap().display());
    eprintln!("model:  {}", status.model.display());
    eprintln!("mmproj: {}", status.mmproj.display());
    eprintln!("images: {}", images.len());
    eprintln!("first request includes server start and model load");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let vlm = Vlm::new(paths);

    runtime.block_on(async {
        let mut timings: BTreeMap<&'static str, Vec<f64>> = BTreeMap::new();

        for image in &images {
            let bytes = std::fs::read(image)?;
            let mime = vlm::mime_for_path(image);
            let name = image
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| image.display().to_string());
            println!("\n=== {name} ({mime}, {} KiB)", bytes.len() / 1024);

            let actions = explicit_actions
                .clone()
                .unwrap_or_else(|| actions_for(image));

            for action in actions {
                run_action(&vlm, &bytes, mime, action, &mut timings).await;
            }
            run_caption(&vlm, &bytes, mime, &mut timings).await;
        }

        vlm.stop().await;
        print_summary(&timings);
        Ok::<(), anyhow::Error>(())
    })?;

    Ok(())
}

async fn run_action(
    vlm: &Vlm,
    bytes: &[u8],
    mime: &str,
    action: ImageAction,
    timings: &mut BTreeMap<&'static str, Vec<f64>>,
) {
    let started = Instant::now();
    let result = vlm.run(action, bytes, mime).await;
    let elapsed = started.elapsed();
    match result {
        Ok(text) => {
            println!(
                "\n--- {} ({:.2}s, {} chars)",
                action.label(),
                seconds(elapsed),
                text.chars().count()
            );
            println!("{text}");
            timings
                .entry(action.label())
                .or_default()
                .push(seconds(elapsed));
        }
        Err(error) => {
            println!(
                "\n--- {} ERROR ({:.2}s): {error}",
                action.label(),
                seconds(elapsed)
            );
        }
    }
}

async fn run_caption(
    vlm: &Vlm,
    bytes: &[u8],
    mime: &str,
    timings: &mut BTreeMap<&'static str, Vec<f64>>,
) {
    let started = Instant::now();
    let result = vlm.caption(bytes, mime).await;
    let elapsed = started.elapsed();
    match result {
        Ok(text) => {
            println!(
                "\n--- Caption (search phrase) ({:.2}s, {} chars)",
                seconds(elapsed),
                text.chars().count()
            );
            println!("{text}");
            timings
                .entry("Caption (search phrase)")
                .or_default()
                .push(seconds(elapsed));
        }
        Err(error) => {
            println!("\n--- Caption ERROR ({:.2}s): {error}", seconds(elapsed));
        }
    }
}

fn print_summary(timings: &BTreeMap<&'static str, Vec<f64>>) {
    println!("\n=== Summary (seconds, includes first-request model load)");
    for (label, values) in timings {
        let total: f64 = values.iter().sum();
        let average = total / values.len() as f64;
        let max = values.iter().copied().fold(0.0_f64, f64::max);
        println!(
            "{label:28} n={:<2} avg={average:.2} max={max:.2}",
            values.len()
        );
    }
}

fn collect_images(dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut images = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_file() && is_image(&path) {
            images.push(path);
        }
    }
    Ok(images)
}

fn is_image(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| extension.to_ascii_lowercase())
            .as_deref(),
        Some("png" | "jpg" | "jpeg" | "webp" | "bmp")
    )
}

fn actions_for(path: &Path) -> Vec<ImageAction> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let mut actions = Vec::new();

    if name.contains("table") {
        add(&mut actions, ImageAction::Markdown);
        add(&mut actions, ImageAction::Csv);
    }
    if name.contains("code") {
        add(&mut actions, ImageAction::Code);
    }
    if name.contains("chart") {
        add(&mut actions, ImageAction::Csv);
    }
    if name.contains("equation") || name.contains("math") {
        add(&mut actions, ImageAction::Latex);
    }
    if name.contains("receipt") || name.contains("invoice") {
        add(&mut actions, ImageAction::Json);
        add(&mut actions, ImageAction::Markdown);
    }
    if name.contains("ui") || name.contains("screenshot") || name.contains("settings") {
        add(&mut actions, ImageAction::Markdown);
    }
    if name.contains("document") || name.contains("article") || name.contains("notes") {
        add(&mut actions, ImageAction::Markdown);
    }
    if name.contains("diagram") || name.contains("flow") {
        add(&mut actions, ImageAction::Describe);
    }
    if name.contains("photo") || name.contains("wallpaper") {
        add(&mut actions, ImageAction::Describe);
    }
    if name.contains("handwriting") || name.contains("note") {
        add(&mut actions, ImageAction::ReadText);
    }
    if name.contains("translate") || name.contains("french") || name.contains("german") {
        add(&mut actions, ImageAction::Translate);
    }

    if actions.is_empty() {
        add(&mut actions, ImageAction::Describe);
        add(&mut actions, ImageAction::ReadText);
    }
    add(&mut actions, ImageAction::Describe);
    actions
}

fn add(actions: &mut Vec<ImageAction>, action: ImageAction) {
    if !actions.contains(&action) {
        actions.push(action);
    }
}

fn parse_action(value: &str) -> Option<ImageAction> {
    match value.trim().to_ascii_lowercase().as_str() {
        "markdown" | "md" => Some(ImageAction::Markdown),
        "code" => Some(ImageAction::Code),
        "latex" | "math" => Some(ImageAction::Latex),
        "csv" => Some(ImageAction::Csv),
        "json" => Some(ImageAction::Json),
        "translate" | "translation" => Some(ImageAction::Translate),
        "describe" | "description" | "alt" => Some(ImageAction::Describe),
        "read" | "text" | "ocr" => Some(ImageAction::ReadText),
        _ => None,
    }
}

fn seconds(duration: Duration) -> f64 {
    duration.as_secs_f64()
}

fn exists(path: &Path) -> &'static str {
    if path.is_file() {
        "present"
    } else {
        "missing"
    }
}
