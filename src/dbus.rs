use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;

use crate::capture::CaptureMode;
use crate::db::{Db, Item};
use crate::infer::Infer;
use crate::paths::Paths;
use crate::secrets::SecretFilter;

#[derive(Debug, Clone)]
pub enum UiCommand {
    ShowHistory(Option<String>),
    Capture(CaptureMode),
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

    pub fn capture(&self, mode: CaptureMode) {
        eprintln!("clipshot: capture requested ({})", mode.as_str());
        self.send(UiCommand::Capture(mode));

        let handle = self.clone();
        self.runtime.spawn(async move {
            match crate::capture::capture(mode).await {
                Ok(bytes) => {
                    if let Err(error) = handle.ingest_capture(mode, bytes).await {
                        eprintln!("clipshot: capture ingest failed: {error}");
                    }
                }
                Err(error) => eprintln!("clipshot: capture failed: {error}"),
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

    async fn ingest_capture(&self, mode: CaptureMode, bytes: Vec<u8>) -> anyhow::Result<()> {
        let (width, height) = image::load_from_memory(&bytes)
            .map(|image| (image.width(), image.height()))
            .unwrap_or((0, 0));
        let thumb_bytes = bytes.clone();
        let thumbnail = tokio::task::spawn_blocking(move || make_thumbnail(&thumb_bytes))
            .await
            .map_err(|error| anyhow::anyhow!("thumbnail task failed: {error}"))??;

        let sha256 = crate::db::sha256_hex(&bytes);

        let paths = self.paths.clone();
        let ocr_bytes = bytes.clone();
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

        let source_app = None;
        let (id, is_new) =
            self.db
                .insert_image(&sha256, Some(&thumbnail), text.as_deref(), source_app)?;

        if let Some(text) = &text {
            if let Err(error) = self.set_clipboard_text(text).await {
                eprintln!("clipshot: setting capture text on clipboard failed: {error}");
            }
        }

        eprintln!(
            "clipshot: stored capture {id} (new={is_new}, mode={}, size={width}x{height}, bytes={}, ocr={}, ocr_ms={ocr_ms})",
            mode.as_str(),
            bytes.len(),
            text.is_some()
        );

        if let Some(text) = text {
            if is_new || !self.db.has_vector(id)? {
                self.embed_item(id, text);
            }
        }

        self.send(UiCommand::Refresh);
        Ok(())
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

    let Some(format) = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"]
        .iter()
        .find(|candidate| formats.iter().any(|format| format == *candidate))
        .map(|format| (*format).to_owned())
    else {
        // Images are ingested in S3; ignore until OCR exists.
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

    let source = if source_app.is_empty() {
        None
    } else {
        Some(source_app.as_str())
    };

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
}

#[derive(Clone)]
pub struct AppInterface {
    handle: AppHandle,
}

#[zbus::interface(name = "org.clipshot.App")]
impl AppInterface {
    #[zbus(name = "Capture")]
    async fn capture(&self) -> zbus::fdo::Result<()> {
        self.handle.capture(CaptureMode::Region);
        Ok(())
    }

    #[zbus(name = "CaptureWindow")]
    async fn capture_window(&self) -> zbus::fdo::Result<()> {
        self.handle.capture(CaptureMode::Window);
        Ok(())
    }

    #[zbus(name = "CaptureScreen")]
    async fn capture_screen(&self) -> zbus::fdo::Result<()> {
        self.handle.capture(CaptureMode::Screen);
        Ok(())
    }

    #[zbus(name = "CaptureMonitor")]
    async fn capture_monitor(&self) -> zbus::fdo::Result<()> {
        self.handle.capture(CaptureMode::Monitor);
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
