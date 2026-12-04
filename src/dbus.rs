use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use tokio::sync::mpsc::UnboundedSender;

use crate::capture::CaptureMode;
use crate::db::{Db, Item};
use crate::infer::Infer;
use crate::paths::Paths;
use crate::secrets::SecretFilter;

/// Reject absurd clipboard payloads before decoding them.
const MAX_CLIPBOARD_IMAGE_BYTES: usize = 64 * 1024 * 1024;
/// Retention for manager-owned clipboard images: age out unpinned rows.
const MAX_IMAGE_ITEMS: usize = 500;
const MAX_IMAGE_STORE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const IMAGE_FORMATS: &[&str] = &["image/png", "image/jpeg", "image/webp", "image/bmp"];

#[derive(Debug, Clone)]
pub enum UiCommand {
    ShowHistory(Option<String>),
    Capture(CaptureMode),
    OcrRegion,
    SetPaused(bool),
    SetPinned(String, bool),
    Forget(String),
    Refresh,
    SearchResults { generation: u64, items: Vec<Item> },
    Quit,
}

#[derive(Clone)]
pub struct AppHandle {
    tx: UnboundedSender<UiCommand>,
    db: Arc<Db>,
    paths: Arc<Paths>,
    filter: Arc<SecretFilter>,
    infer: Arc<Infer>,
    runtime: tokio::runtime::Handle,
    paused: Arc<AtomicBool>,
    last_written: Arc<Mutex<Option<(String, Instant)>>>,
}

impl AppHandle {
    pub fn new(
        tx: UnboundedSender<UiCommand>,
        db: Arc<Db>,
        paths: Arc<Paths>,
        filter: Arc<SecretFilter>,
        infer: Arc<Infer>,
        runtime: tokio::runtime::Handle,
    ) -> Self {
        Self {
            tx,
            db,
            paths,
            filter,
            infer,
            runtime,
            paused: Arc::new(AtomicBool::new(false)),
            last_written: Arc::new(Mutex::new(None)),
        }
    }

    fn send(&self, command: UiCommand) {
        if self.tx.send(command).is_err() {
            eprintln!("clipshot: UI command channel is closed");
        }
    }

    pub fn show_history(&self, query: Option<String>) {
        eprintln!(
            "clipshot: ShowHistory requested{}",
            if query.is_some() { " with query" } else { "" }
        );
        self.send(UiCommand::ShowHistory(query));
    }

    /// Screenshot tool only: save the PNG to ~/Pictures/clipshot and copy it to
    /// the clipboard. History is created by the clipboard manager when the
    /// extension reports the new clipboard owner.
    pub fn screenshot(&self, mode: CaptureMode) {
        eprintln!("clipshot: screenshot requested ({})", mode.as_str());
        self.send(UiCommand::Capture(mode));

        let handle = self.clone();
        self.runtime.spawn(async move {
            match crate::capture::capture(mode).await {
                Ok(bytes) => {
                    if let Err(error) = handle.save_and_copy_screenshot(mode, bytes).await {
                        eprintln!("clipshot: screenshot failed: {error}");
                    }
                }
                Err(error) => eprintln!("clipshot: capture failed: {error}"),
            }
        });
    }

    /// OCR only: no image is saved and no image row is created. The text is
    /// copied to the clipboard and stored as a text history entry.
    pub fn ocr_region(&self) {
        eprintln!("clipshot: OCR region requested");
        self.send(UiCommand::OcrRegion);

        let handle = self.clone();
        self.runtime.spawn(async move {
            match crate::capture::capture(CaptureMode::Region).await {
                Ok(bytes) => {
                    if let Err(error) = handle.ingest_ocr(bytes).await {
                        eprintln!("clipshot: OCR ingest failed: {error}");
                    }
                }
                Err(error) => eprintln!("clipshot: OCR capture failed: {error}"),
            }
        });
    }

    pub fn quit(&self) {
        eprintln!("clipshot: Quit requested");
        self.send(UiCommand::Quit);
    }

    pub fn set_paused(&self, paused: bool) {
        eprintln!(
            "clipshot: recording {}",
            if paused { "paused" } else { "resumed" }
        );
        self.paused.store(paused, Ordering::SeqCst);
        self.send(UiCommand::SetPaused(paused));
    }

    pub fn paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// Ask the extension to set the clipboard, restore the remembered focus and
    /// inject the paste shortcut. The extension is the only component allowed
    /// to do this while clipshot is unfocused.
    pub fn paste_text(&self, text: String) {
        self.mark_written(&text);
        let runtime = self.runtime.clone();
        runtime.spawn(async move {
            if let Err(error) = call_extension_paste(&text).await {
                eprintln!("clipshot: paste via extension failed: {error}");
            }
        });
    }

    fn mark_written(&self, text: &str) {
        if let Ok(mut slot) = self.last_written.lock() {
            *slot = Some((text.to_owned(), Instant::now()));
        }
    }

    /// True when this value is the one clipshot just wrote to the clipboard.
    /// The slot is cleared either way so a later genuine copy is not lost.
    fn is_self_write(&self, text: &str) -> bool {
        let Ok(mut slot) = self.last_written.lock() else {
            return false;
        };
        let Some((value, at)) = slot.as_ref() else {
            return false;
        };
        let matched = value == text && at.elapsed() < Duration::from_secs(2);
        *slot = None;
        matched
    }

    async fn save_and_copy_screenshot(
        &self,
        mode: CaptureMode,
        bytes: Vec<u8>,
    ) -> anyhow::Result<()> {
        let (width, height) = image::load_from_memory(&bytes)
            .map(|image| (image.width(), image.height()))
            .unwrap_or((0, 0));
        let sha256 = crate::db::sha256_hex(&bytes);

        let saved = save_screenshot(&self.paths, &bytes, &sha256);
        let saved_text = match &saved {
            Ok(path) => format!("saved to {}", path.display()),
            Err(error) => format!("not saved: {error}"),
        };
        if let Err(error) = &saved {
            eprintln!("clipshot: saving screenshot failed: {error}");
        }

        let copied = match self.set_clipboard_image(&bytes).await {
            Ok(()) => "copied",
            Err(error) => {
                eprintln!("clipshot: setting screenshot on clipboard failed: {error}");
                "not copied"
            }
        };

        eprintln!(
            "clipshot: screenshot {copied} ({saved_text}, mode={}, size={width}x{height}, bytes={})",
            mode.as_str(),
            bytes.len()
        );
        Ok(())
    }

    async fn ingest_ocr(&self, bytes: Vec<u8>) -> anyhow::Result<()> {
        let paths = self.paths.clone();
        let ocr_started = Instant::now();
        let text = tokio::task::spawn_blocking(move || crate::ocr::recognize(&paths, &bytes))
            .await
            .map_err(|error| anyhow::anyhow!("OCR task failed: {error}"))??;
        let ocr_ms = ocr_started.elapsed().as_millis();

        if text.trim().is_empty() {
            eprintln!("clipshot: OCR produced no text; nothing stored");
            return Ok(());
        }

        let (id, is_new) = self.db.insert_text(&text, None)?;
        self.set_clipboard_text(&text).await?;
        eprintln!(
            "clipshot: stored OCR text {id} (new={is_new}, bytes={}, ocr_ms={ocr_ms})",
            text.len()
        );

        if is_new || !self.db.has_vector(id)? {
            self.embed_item(id, text);
        }

        self.send(UiCommand::Refresh);
        Ok(())
    }

    /// The clipboard manager's image path: pull the bytes, keep a manager-owned
    /// full-resolution PNG, index OCR text for search only, and embed the image.
    async fn ingest_clipboard_image(
        &self,
        bytes: Vec<u8>,
        format: &str,
        source_app: &str,
    ) -> anyhow::Result<()> {
        let started = Instant::now();
        let png = tokio::task::spawn_blocking(move || normalize_png(&bytes))
            .await
            .map_err(|error| anyhow::anyhow!("image normalize task failed: {error}"))??;
        let sha256 = crate::db::sha256_hex(&png);
        let path = self.ensure_managed_image(&sha256, &png)?;

        let thumb_bytes = png.clone();
        let thumbnail = tokio::task::spawn_blocking(move || make_thumbnail(&thumb_bytes))
            .await
            .map_err(|error| anyhow::anyhow!("thumbnail task failed: {error}"))??;

        let paths = self.paths.clone();
        let ocr_bytes = png.clone();
        let ocr_started = Instant::now();
        let ocr_result =
            tokio::task::spawn_blocking(move || crate::ocr::recognize(&paths, &ocr_bytes))
                .await
                .map_err(|error| anyhow::anyhow!("OCR task failed: {error}"))?;
        let ocr_ms = ocr_started.elapsed().as_millis();
        let text = match ocr_result {
            Ok(text) if !text.trim().is_empty() => Some(text),
            Ok(_) => None,
            Err(error) => {
                eprintln!("clipshot: OCR unavailable: {error}");
                None
            }
        };

        let source = if source_app.is_empty() {
            None
        } else {
            Some(source_app)
        };
        let path_text = path.to_string_lossy().into_owned();
        let (id, is_new) = self.db.insert_image(
            &sha256,
            Some(&thumbnail),
            text.as_deref(),
            source,
            Some(&path_text),
        )?;

        eprintln!(
            "clipshot: stored clipboard image {id} (new={is_new}, format={format}, bytes={}, ocr={}, ocr_ms={ocr_ms}, ingest_ms={})",
            png.len(),
            text.is_some(),
            started.elapsed().as_millis()
        );

        if is_new || !self.db.has_vector(id)? {
            self.embed_image_item(id, png, text);
        }
        self.prune_images();
        self.send(UiCommand::Refresh);
        Ok(())
    }

    /// Keep a full-resolution, manager-owned copy so history survives moving or
    /// deleting the user-visible screenshot. Hardlink avoids duplicate storage.
    fn ensure_managed_image(&self, sha256: &str, png: &[u8]) -> anyhow::Result<std::path::PathBuf> {
        use std::os::unix::fs::PermissionsExt;

        let dir = self.paths.images_dir();
        std::fs::create_dir_all(&dir)?;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));

        let target = dir.join(format!("{sha256}.png"));
        if target
            .metadata()
            .map(|metadata| metadata.len() > 0)
            .unwrap_or(false)
        {
            return Ok(target);
        }
        let _ = std::fs::remove_file(&target);

        if let Some(source) = find_saved_screenshot(&self.paths, sha256) {
            match std::fs::hard_link(&source, &target) {
                Ok(()) => return Ok(target),
                Err(error) => {
                    eprintln!("clipshot: hardlinking screenshot failed ({error}); copying bytes")
                }
            }
        }

        std::fs::write(&target, png)?;
        let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600));
        Ok(target)
    }

    /// Age out unpinned images once the count or managed bytes exceed the cap.
    fn prune_images(&self) {
        let rows: Vec<_> = match self.db.image_rows() {
            Ok(rows) => rows.into_iter().filter(|row| !row.pinned).collect(),
            Err(error) => {
                eprintln!("clipshot: image retention query failed: {error}");
                return;
            }
        };

        let mut count = rows.len();
        let mut bytes: u64 = rows
            .iter()
            .map(|row| managed_size(&self.paths, row.path.as_deref()))
            .sum();
        if count <= MAX_IMAGE_ITEMS && bytes <= MAX_IMAGE_STORE_BYTES {
            return;
        }

        let mut removed = 0usize;
        for row in rows {
            if count <= MAX_IMAGE_ITEMS && bytes <= MAX_IMAGE_STORE_BYTES {
                break;
            }
            let size = managed_size(&self.paths, row.path.as_deref());
            if let Err(error) = self.forget(row.id) {
                eprintln!("clipshot: pruning image {} failed: {error}", row.id);
                continue;
            }
            count = count.saturating_sub(1);
            bytes = bytes.saturating_sub(size);
            removed += 1;
        }

        if removed > 0 {
            eprintln!("clipshot: pruned {removed} old image(s); {count} remain, {bytes} bytes");
        }
    }

    pub fn forget(&self, id: i64) -> anyhow::Result<()> {
        let path = self.db.forget(id)?;
        if let Some(path) = path {
            remove_managed_image(&self.paths, &path);
        }
        Ok(())
    }

    fn embed_image_item(&self, id: i64, png: Vec<u8>, text: Option<String>) {
        let db = self.db.clone();
        let infer = self.infer.clone();
        self.runtime.spawn(async move {
            match infer.embed_image(&png).await {
                Ok(vector) => {
                    if let Err(error) = db.set_vector(id, &vector) {
                        eprintln!("clipshot: storing image vector failed: {error}");
                    }
                }
                Err(error) => {
                    eprintln!("clipshot: image embedding unavailable ({error}); using OCR text");
                    if let Some(text) = text {
                        match infer.embed_document(&text).await {
                            Ok(vector) => {
                                if let Err(error) = db.set_vector(id, &vector) {
                                    eprintln!(
                                        "clipshot: storing OCR fallback vector failed: {error}"
                                    );
                                }
                            }
                            Err(error) => {
                                eprintln!("clipshot: text embedding failed: {error}");
                            }
                        }
                    }
                }
            }
        });
    }

    async fn set_clipboard_text(&self, text: &str) -> anyhow::Result<()> {
        let connection = zbus::Connection::session().await?;
        let proxy = zbus::Proxy::new(
            &connection,
            crate::EXT_SERVICE,
            crate::EXT_PATH,
            crate::EXT_IFACE,
        )
        .await?;
        let _: () = proxy.call("SetClipboardText", &(text.to_owned(),)).await?;
        Ok(())
    }

    async fn set_clipboard_image(&self, png: &[u8]) -> anyhow::Result<()> {
        let connection = zbus::Connection::session().await?;
        let proxy = zbus::Proxy::new(
            &connection,
            crate::EXT_SERVICE,
            crate::EXT_PATH,
            crate::EXT_IFACE,
        )
        .await?;
        let _: () = proxy.call("SetClipboardImage", &(png.to_vec(),)).await?;
        Ok(())
    }

    pub async fn search(
        &self,
        query: &str,
        limit: u32,
    ) -> anyhow::Result<Vec<(String, String, f64)>> {
        let results = crate::search::hybrid(&self.db, &self.infer, query, limit).await?;
        Ok(results
            .into_iter()
            .map(|(item, score)| (item.id.to_string(), item.text.unwrap_or_default(), score))
            .collect())
    }

    /// Used by the GTK search entry: run semantic search off the main thread and
    /// post the results back with a generation tag so stale answers are ignored.
    pub fn request_search(&self, query: String, generation: u64) {
        let handle = self.clone();
        self.runtime.spawn(async move {
            match handle.search_items(&query, 50).await {
                Ok(items) => {
                    let _ = handle
                        .tx
                        .send(UiCommand::SearchResults { generation, items });
                }
                Err(error) => eprintln!("clipshot: search failed: {error}"),
            }
        });
    }

    async fn search_items(&self, query: &str, limit: u32) -> anyhow::Result<Vec<Item>> {
        Ok(crate::search::hybrid(&self.db, &self.infer, query, limit)
            .await?
            .into_iter()
            .map(|(item, _)| item)
            .collect())
    }

    fn embed_item(&self, id: i64, text: String) {
        let db = self.db.clone();
        let infer = self.infer.clone();
        self.runtime.spawn(async move {
            match infer.embed_document(&text).await {
                Ok(vector) => {
                    if let Err(error) = db.set_vector(id, &vector) {
                        eprintln!("clipshot: storing vector for item {id} failed: {error}");
                    }
                }
                Err(error) => eprintln!("clipshot: embedding item {id} unavailable: {error}"),
            }
        });
    }

    pub fn db(&self) -> &Arc<Db> {
        &self.db
    }
}

fn save_screenshot(
    paths: &Paths,
    bytes: &[u8],
    sha256: &str,
) -> anyhow::Result<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    let dir = paths.screenshots_dir();
    std::fs::create_dir_all(&dir)?;
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));

    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let path = dir.join(format!(
        "clipshot-{ms}-{}.png",
        &sha256[..8.min(sha256.len())]
    ));
    std::fs::write(&path, bytes)?;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    Ok(path)
}

/// Clipboard images arrive as PNG/JPEG/WebP/BMP. Store and embed one format.
fn normalize_png(bytes: &[u8]) -> anyhow::Result<Vec<u8>> {
    if matches!(image::guess_format(bytes), Ok(image::ImageFormat::Png)) {
        return Ok(bytes.to_vec());
    }
    let image = image::load_from_memory(bytes).context("decoding clipboard image")?;
    let mut out = Vec::new();
    image.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)?;
    Ok(out)
}

/// Find the user-visible screenshot whose filename carries this SHA-256 prefix,
/// so the manager can hardlink instead of duplicating bytes. The full hash is
/// verified before use.
fn find_saved_screenshot(paths: &Paths, sha256: &str) -> Option<std::path::PathBuf> {
    let short = &sha256[..sha256.len().min(8)];
    let suffix = format!("-{short}.png");
    let mut best: Option<(std::time::SystemTime, std::path::PathBuf)> = None;

    for entry in std::fs::read_dir(paths.screenshots_dir()).ok()?.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.starts_with("clipshot-") || !name.ends_with(&suffix) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if crate::db::sha256_hex(&bytes) != sha256 {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        if best
            .as_ref()
            .is_none_or(|(best_time, _)| modified > *best_time)
        {
            best = Some((modified, path));
        }
    }

    best.map(|(_, path)| path)
}

fn managed_size(paths: &Paths, path: Option<&str>) -> u64 {
    path.filter(|path| std::path::Path::new(path).starts_with(paths.images_dir()))
        .and_then(|path| std::fs::metadata(path).ok())
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}

fn remove_managed_image(paths: &Paths, path: &str) {
    if !std::path::Path::new(path).starts_with(paths.images_dir()) {
        return;
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => eprintln!("clipshot: removing managed image failed: {error}"),
    }
}

fn make_thumbnail(bytes: &[u8]) -> anyhow::Result<Vec<u8>> {
    let image = image::load_from_memory(bytes)?;
    let thumbnail = image.thumbnail(320, 320);
    let mut out = Vec::new();
    thumbnail.write_to(
        &mut std::io::Cursor::new(&mut out),
        image::ImageFormat::WebP,
    )?;
    Ok(out)
}

async fn call_extension_paste(text: &str) -> anyhow::Result<()> {
    let connection = zbus::Connection::session().await?;
    let proxy = zbus::Proxy::new(
        &connection,
        crate::EXT_SERVICE,
        crate::EXT_PATH,
        crate::EXT_IFACE,
    )
    .await?;
    let _: () = proxy.call("Paste", &(text.to_owned(),)).await?;
    Ok(())
}

async fn ingest_clipboard(handle: &AppHandle, source_app: String) -> anyhow::Result<()> {
    let connection = zbus::Connection::session().await?;
    let proxy = zbus::Proxy::new(
        &connection,
        crate::EXT_SERVICE,
        crate::EXT_PATH,
        crate::EXT_IFACE,
    )
    .await?;

    let formats: Vec<String> = proxy.call("GetClipboardFormats", &()).await?;
    if formats
        .iter()
        .any(|format| format == "x-kde-passwordManagerHint")
    {
        eprintln!("clipshot: dropped clipboard item (password manager hint)");
        return Ok(());
    }

    let source = if source_app.is_empty() {
        None
    } else {
        Some(source_app.as_str())
    };

    // An image clipboard item wins over any text representation: the manager
    // shows the picture, and OCR is only an index.
    if let Some(format) = IMAGE_FORMATS
        .iter()
        .find(|candidate| formats.iter().any(|format| format == *candidate))
        .copied()
        .or_else(|| {
            formats
                .iter()
                .find(|format| format.starts_with("image/"))
                .map(String::as_str)
        })
    {
        let bytes: Vec<u8> = proxy
            .call("GetClipboardData", &(format.to_owned(),))
            .await?;
        if bytes.is_empty() {
            return Ok(());
        }
        if bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
            eprintln!(
                "clipshot: dropped clipboard image ({} bytes exceeds {} limit)",
                bytes.len(),
                MAX_CLIPBOARD_IMAGE_BYTES
            );
            return Ok(());
        }
        handle
            .ingest_clipboard_image(bytes, format, &source_app)
            .await?;
        return Ok(());
    }

    let Some(format) = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"]
        .iter()
        .find(|candidate| formats.iter().any(|format| format == *candidate))
        .map(|format| (*format).to_owned())
    else {
        return Ok(());
    };

    let bytes: Vec<u8> = proxy.call("GetClipboardData", &(format,)).await?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if text.trim().is_empty() {
        return Ok(());
    }

    if handle.is_self_write(&text) {
        return Ok(());
    }

    if let Some(reason) = handle.filter.should_drop(&text, source) {
        eprintln!("clipshot: dropped clipboard item ({reason:?})");
        return Ok(());
    }

    let (id, is_new) = handle.db.insert_text(&text, source)?;
    eprintln!(
        "clipshot: stored text item {id} (new={is_new}, bytes={})",
        text.len()
    );
    if is_new || !handle.db.has_vector(id)? {
        handle.embed_item(id, text);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_encodes_to_nonempty_webp() {
        let image = image::RgbImage::from_fn(120, 60, |x, y| {
            image::Rgb([(x % 255) as u8, (y % 255) as u8, 80])
        });
        let mut png = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();

        let thumbnail = make_thumbnail(&png).unwrap();
        assert!(!thumbnail.is_empty());
        let decoded = image::load_from_memory(&thumbnail).unwrap();
        assert!(decoded.width() <= 320 && decoded.height() <= 320);
    }

    #[test]
    fn normalize_png_converts_and_preserves_png() {
        let image = image::RgbImage::from_fn(8, 8, |x, y| {
            image::Rgb([(x * 30) as u8, (y * 30) as u8, 90])
        });
        let mut jpeg = Vec::new();
        image
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let png = normalize_png(&jpeg).unwrap();
        assert_eq!(image::guess_format(&png).unwrap(), image::ImageFormat::Png);

        let same = normalize_png(&png).unwrap();
        assert_eq!(same, png);
    }
}

#[derive(Clone)]
pub struct AppInterface {
    handle: AppHandle,
}

#[zbus::interface(name = "org.clipshot.App")]
impl AppInterface {
    #[zbus(name = "Capture")]
    async fn capture(&self) -> zbus::fdo::Result<()> {
        self.handle.screenshot(CaptureMode::Region);
        Ok(())
    }

    #[zbus(name = "CaptureWindow")]
    async fn capture_window(&self) -> zbus::fdo::Result<()> {
        self.handle.screenshot(CaptureMode::Window);
        Ok(())
    }

    #[zbus(name = "CaptureScreen")]
    async fn capture_screen(&self) -> zbus::fdo::Result<()> {
        self.handle.screenshot(CaptureMode::Screen);
        Ok(())
    }

    #[zbus(name = "CaptureMonitor")]
    async fn capture_monitor(&self) -> zbus::fdo::Result<()> {
        self.handle.screenshot(CaptureMode::Monitor);
        Ok(())
    }

    #[zbus(name = "OcrRegion")]
    async fn ocr_region(&self) -> zbus::fdo::Result<()> {
        self.handle.ocr_region();
        Ok(())
    }

    #[zbus(name = "ShowHistory")]
    async fn show_history(&self) -> zbus::fdo::Result<()> {
        self.handle.show_history(None);
        Ok(())
    }

    #[zbus(name = "ShowHistoryFor")]
    async fn show_history_for(&self, query: String) -> zbus::fdo::Result<()> {
        self.handle.show_history(Some(query));
        Ok(())
    }

    #[zbus(name = "Search")]
    async fn search(
        &self,
        query: String,
        limit: u32,
    ) -> zbus::fdo::Result<Vec<(String, String, f64)>> {
        self.handle
            .search(&query, limit.clamp(1, 500))
            .await
            .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))
    }

    #[zbus(name = "Pause")]
    async fn pause(&self) -> zbus::fdo::Result<()> {
        self.handle.set_paused(true);
        Ok(())
    }

    #[zbus(name = "Resume")]
    async fn resume(&self) -> zbus::fdo::Result<()> {
        self.handle.set_paused(false);
        Ok(())
    }

    #[zbus(name = "Pinned")]
    async fn pinned(&self, id: String, pinned: bool) -> zbus::fdo::Result<()> {
        self.handle.send(UiCommand::SetPinned(id, pinned));
        Ok(())
    }

    #[zbus(name = "Forget")]
    async fn forget(&self, id: String) -> zbus::fdo::Result<()> {
        self.handle.send(UiCommand::Forget(id));
        Ok(())
    }

    #[zbus(name = "Quit")]
    async fn quit(&self) -> zbus::fdo::Result<()> {
        self.handle.quit();
        Ok(())
    }

    #[zbus(name = "NotifyClipboardChanged")]
    async fn notify_clipboard_changed(&self, source_app: String) -> zbus::fdo::Result<()> {
        if self.handle.paused() {
            return Ok(());
        }

        let handle = self.handle.clone();
        tokio::spawn(async move {
            if let Err(error) = ingest_clipboard(&handle, source_app).await {
                eprintln!("clipshot: clipboard ingest failed: {error}");
            }
        });
        Ok(())
    }

    #[zbus(property, name = "Paused")]
    fn paused(&self) -> bool {
        self.handle.paused()
    }
}

/// Own org.clipshot.App and export the interface. Returns the live connection;
/// the caller must keep it alive for as long as the process runs.
pub async fn serve(handle: AppHandle) -> anyhow::Result<zbus::Connection> {
    let connection = zbus::connection::Builder::session()?
        .name(crate::APP_ID)?
        .serve_at(crate::APP_PATH, AppInterface { handle })?
        .build()
        .await?;

    eprintln!(
        "clipshot: exported {} at {}",
        crate::APP_ID,
        crate::APP_PATH
    );
    Ok(connection)
}
