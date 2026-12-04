use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc::UnboundedSender;

use crate::capture::CaptureMode;
use crate::db::Db;

#[derive(Debug, Clone)]
pub enum UiCommand {
    ShowHistory(Option<String>),
    Capture(CaptureMode),
    SetPaused(bool),
    SetPinned(String, bool),
    Forget(String),
    Quit,
}

#[derive(Clone)]
pub struct AppHandle {
    tx: UnboundedSender<UiCommand>,
    db: Arc<Db>,
    paused: Arc<AtomicBool>,
}

impl AppHandle {
    pub fn new(tx: UnboundedSender<UiCommand>, db: Arc<Db>) -> Self {
        Self {
            tx,
            db,
            paused: Arc::new(AtomicBool::new(false)),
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

    pub fn search(&self, query: &str, limit: u32) -> anyhow::Result<Vec<(String, String, f64)>> {
        let items = if query.trim().is_empty() {
            self.db.recent(limit)?
        } else {
            self.db.search_fts(query, limit)?
        };

        Ok(items
            .into_iter()
            .map(|item| (item.id.to_string(), item.text.unwrap_or_default(), 0.0))
            .collect())
    }

    pub fn db(&self) -> &Arc<Db> {
        &self.db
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
        // S1: pull formats/data from org.clipshot.Shell here. Never log contents.
        eprintln!("clipshot: clipboard changed (source: {source_app})");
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
