use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use tokio::sync::{mpsc::UnboundedSender, Notify};

use crate::capture::CaptureMode;
use crate::db::{Db, Item, ReindexItem};
use crate::infer::Infer;
use crate::paths::Paths;
use crate::secrets::{DropReason, FilterKind, SecretFilter};
use crate::settings::{HealthReport, HotkeyBinding, SettingsSnapshot, VlmSnapshot};
use crate::vlm::{self, ImageAction, Vlm, CAPTION_MODEL, CAPTION_PROMPT_VERSION};

/// Retention for manager-owned clipboard images: age out unpinned rows.
const MAX_IMAGE_ITEMS: usize = 500;
const MAX_IMAGE_STORE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const IMAGE_FORMATS: &[&str] = &["image/png", "image/jpeg", "image/webp", "image/bmp"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddingState {
    Ready,
    Indexing,
    Failed,
    NotIndexed,
}

#[derive(Debug, Clone)]
pub enum UiCommand {
    ShowHistory(Option<String>),
    Capture(CaptureMode),
    OcrRegion,
    SetPaused(bool),
    SetPinned(String, bool),
    Forget(String),
    Refresh,
    SearchResults {
        generation: u64,
        items: Vec<Item>,
    },
    SearchFailed {
        generation: u64,
    },
    EmbeddingChanged {
        id: i64,
        state: EmbeddingState,
    },
    VlmResult {
        item: Item,
        action: ImageAction,
        text: String,
    },
    VlmFailed {
        id: i64,
        action: ImageAction,
        message: String,
    },
    CaptionIndexed {
        id: i64,
    },
    Toast(String),
    Settings(SettingsEvent),
    Quit,
}

#[derive(Debug, Clone)]
pub enum SettingsEvent {
    Snapshot(Box<SettingsSnapshot>),
    Health(HealthReport),
    Hotkeys(Vec<HotkeyBinding>),
    ReindexProgress {
        done: usize,
        total: usize,
        failed: usize,
    },
    ReindexFinished {
        indexed: usize,
        failed: usize,
        total: usize,
        error: Option<String>,
    },
    CaptionProgress {
        done: usize,
        total: usize,
        failed: usize,
    },
    CaptionFinished {
        added: usize,
        failed: usize,
        total: usize,
        error: Option<String>,
    },
    Message {
        text: String,
        error: bool,
    },
}

#[derive(Clone)]
pub struct AppHandle {
    tx: UnboundedSender<UiCommand>,
    db: Arc<Db>,
    paths: Arc<Paths>,
    filter: Arc<Mutex<SecretFilter>>,
    infer: Arc<Infer>,
    runtime: tokio::runtime::Handle,
    paused: Arc<AtomicBool>,
    last_written: Arc<Mutex<Option<(String, Instant)>>>,
    embedding: Arc<Mutex<HashMap<i64, EmbeddingState>>>,
    reindexing: Arc<AtomicBool>,
    server_action: Arc<AtomicBool>,
    vlm_server_action: Arc<AtomicBool>,
    vlm: Arc<Vlm>,
    vlm_actions: Arc<AtomicBool>,
    vlm_captions: Arc<AtomicBool>,
    vlm_caption_all: Arc<AtomicBool>,
    vlm_action_active: Arc<AtomicBool>,
    captioning: Arc<AtomicBool>,
    caption_epoch: Arc<AtomicU64>,
    caption_cursor: Arc<AtomicU64>,
    caption_notify: Arc<Notify>,
    caption_attempted: Arc<Mutex<HashSet<i64>>>,
    caption_task_lock: Arc<tokio::sync::Mutex<()>>,
    /// Serialises clipboard pulls so two fast copies cannot interleave their
    /// OCR/DB work or commit out of order.
    ingest_lock: Arc<tokio::sync::Mutex<()>>,
}

impl AppHandle {
    pub fn new(
        tx: UnboundedSender<UiCommand>,
        db: Arc<Db>,
        paths: Arc<Paths>,
        filter: SecretFilter,
        infer: Arc<Infer>,
        vlm: Arc<Vlm>,
        runtime: tokio::runtime::Handle,
    ) -> Self {
        Self {
            tx,
            db,
            paths,
            filter: Arc::new(Mutex::new(filter)),
            infer,
            runtime,
            paused: Arc::new(AtomicBool::new(false)),
            last_written: Arc::new(Mutex::new(None)),
            embedding: Arc::new(Mutex::new(HashMap::new())),
            reindexing: Arc::new(AtomicBool::new(false)),
            server_action: Arc::new(AtomicBool::new(false)),
            vlm_server_action: Arc::new(AtomicBool::new(false)),
            vlm,
            vlm_actions: Arc::new(AtomicBool::new(true)),
            vlm_captions: Arc::new(AtomicBool::new(false)),
            vlm_caption_all: Arc::new(AtomicBool::new(false)),
            vlm_action_active: Arc::new(AtomicBool::new(false)),
            captioning: Arc::new(AtomicBool::new(false)),
            caption_epoch: Arc::new(AtomicU64::new(0)),
            caption_cursor: Arc::new(AtomicU64::new(0)),
            caption_notify: Arc::new(Notify::new()),
            caption_attempted: Arc::new(Mutex::new(HashSet::new())),
            caption_task_lock: Arc::new(tokio::sync::Mutex::new(())),
            ingest_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    fn send(&self, command: UiCommand) {
        if self.tx.send(command).is_err() {
            eprintln!("clipshot: UI command channel is closed");
        }
    }

    fn send_settings(&self, event: SettingsEvent) {
        self.send(UiCommand::Settings(event));
    }

    /// Apply the config loaded at startup without rewriting `config.json`.
    pub fn configure_vlm(
        &self,
        actions: bool,
        captions: bool,
        caption_all: bool,
        idle_minutes: u64,
    ) {
        self.vlm_actions.store(actions, Ordering::SeqCst);
        self.vlm_captions.store(captions, Ordering::SeqCst);
        self.vlm_caption_all.store(caption_all, Ordering::SeqCst);
        self.vlm.set_idle_minutes(idle_minutes);
    }

    pub fn vlm_ready(&self) -> bool {
        vlm::status(&self.paths).ready
    }

    pub fn vlm_actions_enabled(&self) -> bool {
        self.vlm_actions.load(Ordering::SeqCst) && self.vlm_ready()
    }

    pub fn captions_enabled(&self) -> bool {
        self.vlm_captions.load(Ordering::SeqCst)
    }

    pub fn set_vlm_actions(&self, enabled: bool) -> anyhow::Result<()> {
        let mut config = crate::secrets::load_config(&self.paths.config_path)?;
        config.vlm_actions = enabled;
        crate::secrets::save_config(&self.paths.config_path, &config)?;
        self.vlm_actions.store(enabled, Ordering::SeqCst);
        Ok(())
    }

    pub fn set_vlm_captions(&self, enabled: bool) -> anyhow::Result<()> {
        let mut config = crate::secrets::load_config(&self.paths.config_path)?;
        config.vlm_captions = enabled;
        crate::secrets::save_config(&self.paths.config_path, &config)?;
        self.vlm_captions.store(enabled, Ordering::SeqCst);
        if enabled {
            self.clear_caption_attempts();
            self.notify_caption_worker();
        } else {
            // Invalidate any caption already being generated so turning the
            // feature off cannot add a new description afterwards.
            self.caption_epoch.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }

    pub fn set_vlm_caption_all(&self, all: bool) -> anyhow::Result<()> {
        let mut config = crate::secrets::load_config(&self.paths.config_path)?;
        config.vlm_caption_all = all;
        crate::secrets::save_config(&self.paths.config_path, &config)?;
        self.vlm_caption_all.store(all, Ordering::SeqCst);
        self.clear_caption_attempts();
        self.notify_caption_worker();
        Ok(())
    }

    pub fn set_vlm_idle_minutes(&self, minutes: u64) -> anyhow::Result<()> {
        let mut config = crate::secrets::load_config(&self.paths.config_path)?;
        config.vlm_idle_minutes = minutes;
        crate::secrets::save_config(&self.paths.config_path, &config)?;
        self.vlm.set_idle_minutes(minutes);
        Ok(())
    }

    pub fn run_vlm_action(&self, id: i64, action: ImageAction) {
        if self.vlm_action_active.swap(true, Ordering::SeqCst) {
            self.send(UiCommand::VlmFailed {
                id,
                action,
                message: "Another image action is already running".to_owned(),
            });
            return;
        }

        let handle = self.clone();
        self.runtime.spawn(async move {
            let started = Instant::now();
            let result: anyhow::Result<(Item, String)> = async {
                let item = handle
                    .db
                    .items_by_ids(&[id])?
                    .into_iter()
                    .next()
                    .context("image row not found")?;
                if item.kind != "image" {
                    bail!("not an image row");
                }
                let path = item.path.clone().context("image row has no stored file")?;
                let read_path = path.clone();
                let bytes = tokio::task::spawn_blocking(move || std::fs::read(&read_path))
                    .await
                    .map_err(|error| anyhow::anyhow!("image read task failed: {error}"))??;
                let mime = crate::vlm::mime_for_path(std::path::Path::new(&path));
                let text = handle.vlm.run(action, &bytes, mime).await?;
                Ok((item, text))
            }
            .await;

            handle.vlm_action_active.store(false, Ordering::SeqCst);
            match result {
                Ok((item, text)) => {
                    eprintln!(
                        "clipshot: VLM {} for item {id} in {} ms",
                        action.label(),
                        started.elapsed().as_millis()
                    );
                    handle.send(UiCommand::VlmResult { item, action, text });
                }
                Err(error) => {
                    eprintln!(
                        "clipshot: VLM {} for item {id} failed: {error}",
                        action.label()
                    );
                    handle.send(UiCommand::VlmFailed {
                        id,
                        action,
                        message: error.to_string(),
                    });
                }
            }
        });
    }

    fn clear_caption_attempts(&self) {
        if let Ok(mut attempted) = self.caption_attempted.lock() {
            attempted.clear();
        }
        self.caption_cursor.store(0, Ordering::SeqCst);
    }

    fn notify_caption_worker(&self) {
        self.caption_notify.notify_one();
    }

    /// Background caption generation. It only runs when enabled, never blocks
    /// ingest, and skips an image that already failed in this process.
    pub fn start_caption_worker(&self) {
        let handle = self.clone();
        self.runtime.spawn(async move {
            loop {
                if handle.captions_enabled()
                    && !handle.captioning.load(Ordering::SeqCst)
                    && handle.vlm_ready()
                {
                    let sparse = !handle.vlm_caption_all.load(Ordering::SeqCst);
                    let after = handle.caption_cursor.load(Ordering::SeqCst) as i64;
                    let pending = handle
                        .db
                        .images_missing_caption_after(64, sparse, CAPTION_PROMPT_VERSION, after)
                        .unwrap_or_default();
                    if pending.is_empty() {
                        // Reached the end of the current history; start over so
                        // newly copied images and retries are seen next round.
                        handle.caption_cursor.store(0, Ordering::SeqCst);
                    } else {
                        if let Some(last) = pending.last() {
                            handle
                                .caption_cursor
                                .store(last.id as u64, Ordering::SeqCst);
                        }
                        let attempted = handle
                            .caption_attempted
                            .lock()
                            .map(|set| set.clone())
                            .unwrap_or_default();
                        let item = pending
                            .into_iter()
                            .find(|item| !attempted.contains(&item.id));

                        if let Some(item) = item {
                            match handle.caption_one(&item).await {
                                Ok(()) => {
                                    handle.send(UiCommand::CaptionIndexed { id: item.id });
                                    continue;
                                }
                                Err(error) => {
                                    eprintln!("clipshot: caption item {} failed: {error}", item.id);
                                    if let Ok(mut attempted) = handle.caption_attempted.lock() {
                                        attempted.insert(item.id);
                                    }
                                }
                            }
                        }
                    }
                }

                tokio::select! {
                    _ = handle.caption_notify.notified() => {}
                    _ = tokio::time::sleep(Duration::from_secs(20)) => {}
                }
            }
        });
    }

    async fn caption_one(&self, item: &ReindexItem) -> anyhow::Result<()> {
        // The worker and a Settings batch can select the same image. Serialize
        // and re-check after taking the lock so only one model call happens.
        let _task = self.caption_task_lock.lock().await;
        if self
            .db
            .caption_is_current(item.id, CAPTION_PROMPT_VERSION)
            .unwrap_or(false)
        {
            return Ok(());
        }
        let epoch = self.caption_epoch.load(Ordering::SeqCst);
        if !self.captions_enabled() {
            bail!("captions are disabled");
        }
        let path = item.path.as_deref().context("image path missing")?;
        let read_path = path.to_owned();
        let bytes = tokio::task::spawn_blocking(move || std::fs::read(&read_path))
            .await
            .map_err(|error| anyhow::anyhow!("image read task failed: {error}"))??;
        let mime = crate::vlm::mime_for_path(std::path::Path::new(path));
        let caption = self.vlm.caption(&bytes, mime).await?;
        if self.caption_epoch.load(Ordering::SeqCst) != epoch {
            bail!("caption generation was cleared");
        }
        self.db
            .set_caption(item.id, &caption, CAPTION_MODEL, CAPTION_PROMPT_VERSION)?;

        // Clearing descriptions can race the model call. Remove our row if the
        // epoch changed after the write; otherwise a cleared caption could
        // reappear.
        if self.caption_epoch.load(Ordering::SeqCst) != epoch {
            let _ = self.db.remove_caption_if(item.id, &caption);
            bail!("caption generation was cleared");
        }

        match self.infer.embed_document(&caption).await {
            Ok(vector) => {
                if self.caption_epoch.load(Ordering::SeqCst) != epoch {
                    let _ = self.db.remove_caption_if(item.id, &caption);
                    bail!("caption generation was cleared");
                }
                match self.db.set_caption_vector(item.id, &caption, &vector) {
                    Ok(true) => {}
                    Ok(false) => eprintln!(
                        "clipshot: caption vector for item {} skipped (caption was cleared or changed)",
                        item.id
                    ),
                    Err(error) => eprintln!(
                        "clipshot: storing caption vector for item {} failed: {error}",
                        item.id
                    ),
                }
            }
            Err(error) => eprintln!(
                "clipshot: caption embedding unavailable for item {}: {error}",
                item.id
            ),
        }
        Ok(())
    }

    /// One-shot generation used by Settings. The continuous worker pauses while
    /// this runs so the two paths cannot caption the same row concurrently.
    pub fn generate_captions(&self) {
        if !self.vlm_ready() {
            self.send_settings(SettingsEvent::Message {
                text: "Captions need the VLM model and llama-server".to_owned(),
                error: true,
            });
            return;
        }
        if !self.captions_enabled() {
            self.send_settings(SettingsEvent::Message {
                text: "Enable Search descriptions before generating".to_owned(),
                error: false,
            });
            return;
        }
        if self.captioning.swap(true, Ordering::SeqCst) {
            self.send_settings(SettingsEvent::Message {
                text: "Caption generation is already running".to_owned(),
                error: false,
            });
            return;
        }

        let handle = self.clone();
        self.runtime.spawn(async move {
            let sparse = !handle.vlm_caption_all.load(Ordering::SeqCst);
            let total = handle
                .db
                .images_missing_caption_count(sparse, CAPTION_PROMPT_VERSION)
                .unwrap_or(0)
                .max(0) as usize;
            let mut cursor = 0i64;
            let mut done = 0usize;
            let mut added = 0usize;
            let mut failed = 0usize;
            let mut fatal = None;

            loop {
                if !handle.captions_enabled() {
                    break;
                }
                let pending = match handle.db.images_missing_caption_after(
                    32,
                    sparse,
                    CAPTION_PROMPT_VERSION,
                    cursor,
                ) {
                    Ok(items) => items,
                    Err(error) => {
                        fatal = Some(format!("Could not read pending images: {error}"));
                        break;
                    }
                };
                let Some(last_id) = pending.last().map(|item| item.id) else {
                    break;
                };
                cursor = last_id;

                for item in pending {
                    match handle.caption_one(&item).await {
                        Ok(()) => added += 1,
                        Err(error) => {
                            eprintln!("clipshot: caption item {} failed: {error}", item.id);
                            failed += 1;
                        }
                    }
                    done += 1;
                    handle.send_settings(SettingsEvent::CaptionProgress {
                        done,
                        total: total.max(done),
                        failed,
                    });
                }
            }

            handle.captioning.store(false, Ordering::SeqCst);
            handle.send_settings(SettingsEvent::CaptionFinished {
                added,
                failed,
                total: total.max(done),
                error: fatal,
            });
            handle.send(UiCommand::Refresh);
            handle.settings_snapshot();
        });
    }

    pub fn clear_captions(&self) {
        if self.captioning.swap(true, Ordering::SeqCst) {
            self.send_settings(SettingsEvent::Message {
                text: "Wait for caption generation to finish before clearing".to_owned(),
                error: false,
            });
            return;
        }

        // Clearing should not be immediately undone by the background worker.
        // Turning the feature off also makes the UI state honest; the user can
        // enable it again (or press Generate) to rebuild descriptions.
        if self.vlm_captions.load(Ordering::SeqCst) {
            if let Err(error) = self.set_vlm_captions(false) {
                eprintln!("clipshot: saving disabled captions failed: {error}");
            }
        }

        let handle = self.clone();
        self.caption_epoch.fetch_add(1, Ordering::SeqCst);
        self.runtime.spawn_blocking(move || {
            let result = handle.db.clear_captions();
            handle.captioning.store(false, Ordering::SeqCst);
            match result {
                Ok(removed) => {
                    handle.clear_caption_attempts();
                    handle.send_settings(SettingsEvent::Message {
                        text: format!("Cleared {removed} image description(s)"),
                        error: false,
                    });
                    handle.send(UiCommand::Refresh);
                    handle.settings_snapshot();
                }
                Err(error) => handle.send_settings(SettingsEvent::Message {
                    text: format!("Could not clear image descriptions: {error}"),
                    error: true,
                }),
            }
        });
    }

    /// Current embedding state for a row. The DB flag is the durable source of
    /// truth; the in-memory map only adds work that is in flight or failed in
    /// this process.
    pub fn embedding_state(&self, id: i64, embedded: bool) -> EmbeddingState {
        if let Ok(map) = self.embedding.lock() {
            if let Some(state) = map.get(&id) {
                return *state;
            }
        }
        if embedded {
            EmbeddingState::Ready
        } else {
            EmbeddingState::NotIndexed
        }
    }

    /// Number of items currently being embedded, for the footer spinner.
    pub fn embedding_indexing_count(&self) -> usize {
        let Ok(map) = self.embedding.lock() else {
            return 0;
        };
        map.values()
            .filter(|state| **state == EmbeddingState::Indexing)
            .count()
    }

    fn begin_embedding(&self, id: i64) {
        if let Ok(mut map) = self.embedding.lock() {
            map.insert(id, EmbeddingState::Indexing);
        }
        self.send(UiCommand::EmbeddingChanged {
            id,
            state: EmbeddingState::Indexing,
        });
    }

    fn finish_embedding(&self, id: i64, state: EmbeddingState) {
        if let Ok(mut map) = self.embedding.lock() {
            if state == EmbeddingState::Ready {
                map.remove(&id);
            } else {
                map.insert(id, state);
            }
        }
        self.send(UiCommand::EmbeddingChanged { id, state });
    }

    fn clear_embedding(&self, id: i64) {
        if let Ok(mut map) = self.embedding.lock() {
            map.remove(&id);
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

    /// Run the current secret filter. A poisoned lock fails closed: the item is
    /// dropped rather than stored unfiltered.
    fn should_drop(&self, text: &str, source_app: Option<&str>) -> Option<DropReason> {
        match self.filter.lock() {
            Ok(filter) => filter.should_drop(text, source_app),
            Err(_) => Some(DropReason::Pattern),
        }
    }

    fn max_image_bytes(&self) -> usize {
        match self.filter.lock() {
            Ok(filter) => filter.max_image_bytes(),
            Err(_) => 0,
        }
    }

    /// Change one independent secret-filter group, persist the config, and
    /// swap in a newly compiled filter.
    pub fn set_filter_enabled(&self, kind: FilterKind, enabled: bool) -> anyhow::Result<()> {
        let mut config = crate::secrets::load_config(&self.paths.config_path)?;
        kind.set_enabled(&mut config, enabled);
        self.install_secret_filter(&config)
    }

    /// Replace the excluded-application list, persist it, and rebuild the filter.
    pub fn set_excluded_apps(&self, apps: Vec<String>) -> anyhow::Result<()> {
        let mut config = crate::secrets::load_config(&self.paths.config_path)?;
        config.excluded_apps = crate::secrets::normalize_excluded_apps(apps);
        self.install_secret_filter(&config)
    }

    fn install_secret_filter(&self, config: &crate::secrets::Config) -> anyhow::Result<()> {
        let next = SecretFilter::new(config)?;
        crate::secrets::save_config(&self.paths.config_path, config)?;
        let mut slot = self
            .filter
            .lock()
            .map_err(|_| anyhow::anyhow!("secret filter lock is poisoned"))?;
        *slot = next;
        Ok(())
    }

    /// Current persisted exclusion list, used to restore the Settings entry after
    /// a failed save.
    pub fn excluded_apps(&self) -> Vec<String> {
        crate::secrets::load_config(&self.paths.config_path)
            .map(|config| config.excluded_apps)
            .unwrap_or_default()
    }

    /// Privacy state for the first render of the Settings page.
    pub fn privacy_snapshot(&self) -> crate::settings::PrivacySnapshot {
        let config = crate::secrets::load_config(&self.paths.config_path).unwrap_or_default();
        crate::settings::PrivacySnapshot::from_config(&config)
    }

    pub fn settings_snapshot(&self) {
        let handle = self.clone();
        self.runtime.spawn(async move {
            let server = match handle.infer.health().await {
                Ok(status) => status,
                Err(error) => {
                    eprintln!("clipshot: embedding server health check failed: {error}");
                    handle.infer.server_status().await
                }
            };
            let vlm_server = match handle.vlm.health().await {
                Ok(status) => status,
                Err(error) => {
                    eprintln!("clipshot: VLM health check failed: {error}");
                    handle.vlm.server_status().await
                }
            };
            let status = vlm::status(&handle.paths);
            let stats = handle.db.stats().unwrap_or_default();
            let vlm = VlmSnapshot {
                binary: status.binary.map(|path| path.display().to_string()),
                model: status.model.display().to_string(),
                model_ready: status.model.is_file(),
                mmproj: status.mmproj.display().to_string(),
                mmproj_ready: status.mmproj.is_file(),
                log_path: handle
                    .paths
                    .data_dir
                    .join("llama-vlm.log")
                    .display()
                    .to_string(),
                server: vlm_server,
                idle_minutes: handle.vlm.idle_minutes(),
                actions: handle.vlm_actions.load(Ordering::SeqCst),
                captions: handle.vlm_captions.load(Ordering::SeqCst),
                caption_all: handle.vlm_caption_all.load(Ordering::SeqCst),
                caption_count: stats.captions,
                image_count: stats.image_items,
            };

            match crate::settings::snapshot(
                &handle.db,
                &handle.paths,
                server,
                handle.infer.idle_minutes(),
                vlm,
            ) {
                Ok(snapshot) => handle.send_settings(SettingsEvent::Snapshot(Box::new(snapshot))),
                Err(error) => handle.send_settings(SettingsEvent::Message {
                    text: format!("Could not read settings: {error}"),
                    error: true,
                }),
            }
        });
    }

    /// Stop the embedding child after the configured quiet period. Runs while
    /// the app is resident; 0 minutes disables it.
    pub fn start_idle_monitor(&self) {
        let handle = self.clone();
        self.runtime.spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                let embed_slept = handle.infer.sleep_if_idle().await;
                let vlm_slept = handle.vlm.sleep_if_idle().await;
                if embed_slept || vlm_slept {
                    handle.settings_snapshot();
                }
            }
        });
    }

    pub fn idle_minutes(&self) -> u64 {
        self.infer.idle_minutes()
    }

    pub fn vlm_idle_minutes(&self) -> u64 {
        self.vlm.idle_minutes()
    }

    pub fn set_idle_minutes(&self, minutes: u64) -> anyhow::Result<()> {
        let mut config = crate::secrets::load_config(&self.paths.config_path)?;
        config.llama_idle_minutes = minutes;
        crate::secrets::save_config(&self.paths.config_path, &config)?;
        self.infer.set_idle_minutes(minutes);
        Ok(())
    }

    pub fn request_hotkeys(&self) {
        let handle = self.clone();
        self.runtime.spawn(async move {
            let result: anyhow::Result<Vec<HotkeyBinding>> = async {
                let bindings: Vec<(String, Vec<String>)> =
                    extension_request("GetHotkeys", &()).await?;
                Ok(bindings
                    .into_iter()
                    .map(|(name, accelerators)| HotkeyBinding { name, accelerators })
                    .collect())
            }
            .await;

            match result {
                Ok(bindings) => handle.send_settings(SettingsEvent::Hotkeys(bindings)),
                Err(error) => handle.send_settings(SettingsEvent::Message {
                    text: format!("Could not read clipshot hotkeys: {error}"),
                    error: true,
                }),
            }
        });
    }

    pub fn set_hotkey(&self, name: String, accelerators: Vec<String>) {
        self.set_hotkeys(vec![(name, accelerators)]);
    }

    pub fn set_hotkeys(&self, bindings: Vec<(String, Vec<String>)>) {
        let handle = self.clone();
        self.runtime.spawn(async move {
            let mut error = None;
            for (name, accelerators) in bindings {
                if let Err(cause) = extension_call("SetHotkey", &(name, accelerators)).await {
                    eprintln!("clipshot: set hotkey failed: {cause}");
                    error = Some(cause);
                    break;
                }
            }
            // A recording session always re-enables the global bindings; this
            // is harmless for scripted updates too.
            let _ = extension_call("PauseHotkeys", &(false,)).await;
            if let Some(error) = error {
                handle.send_settings(SettingsEvent::Message {
                    text: format!("Could not set hotkey: {error}"),
                    error: true,
                });
            }
            handle.request_hotkeys();
        });
    }

    pub fn reset_hotkey(&self, name: String) {
        let handle = self.clone();
        self.runtime.spawn(async move {
            let result = extension_call("ResetHotkey", &(name,)).await;
            let _ = extension_call("PauseHotkeys", &(false,)).await;
            if let Err(error) = result {
                handle.send_settings(SettingsEvent::Message {
                    text: format!("Could not reset hotkey: {error}"),
                    error: true,
                });
            }
            handle.request_hotkeys();
        });
    }

    pub fn pause_hotkeys(&self, paused: bool) {
        self.runtime.spawn(async move {
            if let Err(error) = extension_call("PauseHotkeys", &(paused,)).await {
                eprintln!("clipshot: could not pause hotkeys: {error}");
            }
        });
    }

    pub fn check_database(&self) {
        let db = self.db.clone();
        let paths = self.paths.clone();
        let handle = self.clone();
        self.runtime
            .spawn_blocking(move || match crate::settings::check(&db, &paths) {
                Ok(report) => handle.send_settings(SettingsEvent::Health(report)),
                Err(error) => handle.send_settings(SettingsEvent::Message {
                    text: format!("Database check failed: {error}"),
                    error: true,
                }),
            });
    }

    pub fn optimize_database(&self) {
        let handle = self.clone();
        self.runtime
            .spawn_blocking(move || match handle.db.optimize() {
                Ok(()) => {
                    handle.send_settings(SettingsEvent::Message {
                        text: "Database optimized".to_owned(),
                        error: false,
                    });
                    handle.settings_snapshot();
                }
                Err(error) => handle.send_settings(SettingsEvent::Message {
                    text: format!("Optimize failed: {error}"),
                    error: true,
                }),
            });
    }

    pub fn rebuild_search_index(&self) {
        let handle = self.clone();
        self.runtime
            .spawn_blocking(move || match handle.db.rebuild_fts() {
                Ok(()) => {
                    handle.send_settings(SettingsEvent::Message {
                        text: "Search index rebuilt".to_owned(),
                        error: false,
                    });
                    handle.settings_snapshot();
                }
                Err(error) => handle.send_settings(SettingsEvent::Message {
                    text: format!("Search index rebuild failed: {error}"),
                    error: true,
                }),
            });
    }

    pub fn reindex_embeddings(&self) {
        if self.reindexing.swap(true, Ordering::SeqCst) {
            self.send_settings(SettingsEvent::Message {
                text: "Reindex is already running".to_owned(),
                error: false,
            });
            return;
        }

        let handle = self.clone();
        self.runtime.spawn(async move {
            let readiness = crate::infer::status(&handle.paths);
            if !readiness.ready {
                handle.reindexing.store(false, Ordering::SeqCst);
                handle.send_settings(SettingsEvent::Message {
                    text: "Reindex needs the llama-server binary and embedding model".to_owned(),
                    error: true,
                });
                handle.settings_snapshot();
                return;
            }

            let total = match handle.db.stats() {
                Ok(stats) => {
                    let caption_vectors = handle
                        .db
                        .caption_vector_missing_count()
                        .unwrap_or(0)
                        .max(0) as usize;
                    stats.missing_vectors.max(0) as usize + caption_vectors
                }
                Err(error) => {
                    handle.reindexing.store(false, Ordering::SeqCst);
                    handle.send_settings(SettingsEvent::Message {
                        text: format!(
                            "Reindex failed: could not count missing embeddings: {error}"
                        ),
                        error: true,
                    });
                    return;
                }
            };

            let mut cursor = 0i64;
            let mut done = 0usize;
            let mut indexed = 0usize;
            let mut failed = 0usize;
            let mut fatal = None;

            loop {
                let pending = match handle.db.missing_vector_items_after(16, cursor) {
                    Ok(items) => items,
                    Err(error) => {
                        fatal = Some(format!("Could not read pending items: {error}"));
                        break;
                    }
                };
                let Some(last_id) = pending.last().map(|item| item.id) else {
                    break;
                };
                cursor = last_id;

                for item in pending {
                    handle.begin_embedding(item.id);
                    let result = embed_reindex_item(&handle.infer, &item).await;
                    match result {
                        Ok(vector) => match handle.db.set_vector(item.id, &vector) {
                            Ok(()) => {
                                finish_embedding_task(
                                    &handle.db,
                                    &handle,
                                    item.id,
                                    EmbeddingState::Ready,
                                );
                                indexed += 1;
                            }
                            Err(error) => {
                                eprintln!(
                                    "clipshot: reindex storing vector for item {} failed: {error}",
                                    item.id
                                );
                                finish_embedding_task(
                                    &handle.db,
                                    &handle,
                                    item.id,
                                    EmbeddingState::Failed,
                                );
                                failed += 1;
                            }
                        },
                        Err(error) => {
                            eprintln!("clipshot: reindex item {} failed: {error}", item.id);
                            finish_embedding_task(
                                &handle.db,
                                &handle,
                                item.id,
                                EmbeddingState::Failed,
                            );
                            failed += 1;
                        }
                    }

                    done += 1;
                    handle.send_settings(SettingsEvent::ReindexProgress {
                        done,
                        total: total.max(done),
                        failed,
                    });
                }
            }

            if fatal.is_none() {
                let mut caption_cursor = 0i64;
                loop {
                    let pending = match handle
                        .db
                        .caption_vector_candidates(16, caption_cursor)
                    {
                        Ok(items) => items,
                        Err(error) => {
                            fatal = Some(format!("Could not read caption vectors: {error}"));
                            break;
                        }
                    };
                    let Some(last_id) = pending.last().map(|(id, _)| *id) else {
                        break;
                    };
                    caption_cursor = last_id;

                    for (id, text) in pending {
                        match handle.infer.embed_document(&text).await {
                            Ok(vector) => match handle.db.set_caption_vector(id, &text, &vector) {
                                Ok(true) => indexed += 1,
                                Ok(false) => eprintln!(
                                    "clipshot: reindex caption vector for item {id} skipped (caption changed or was cleared)"
                                ),
                                Err(error) => {
                                    eprintln!(
                                        "clipshot: reindex storing caption vector for item {id} failed: {error}"
                                    );
                                    failed += 1;
                                }
                            },
                            Err(error) => {
                                eprintln!(
                                    "clipshot: reindex caption embedding for item {id} failed: {error}"
                                );
                                failed += 1;
                            }
                        }

                        done += 1;
                        handle.send_settings(SettingsEvent::ReindexProgress {
                            done,
                            total: total.max(done),
                            failed,
                        });
                    }
                }
            }

            handle.reindexing.store(false, Ordering::SeqCst);
            handle.send_settings(SettingsEvent::ReindexFinished {
                indexed,
                failed,
                total: total.max(done),
                error: fatal,
            });
            handle.send(UiCommand::Refresh);
            handle.settings_snapshot();
        });
    }

    pub fn restart_embedding_server(&self) {
        if self.server_action.swap(true, Ordering::SeqCst) {
            self.send_settings(SettingsEvent::Message {
                text: "Embedding server action is already running".to_owned(),
                error: false,
            });
            self.settings_snapshot();
            return;
        }

        let handle = self.clone();
        self.runtime.spawn(async move {
            let event = match handle.infer.restart().await {
                Ok(status) => SettingsEvent::Message {
                    text: format!(
                        "Embedding server started on 127.0.0.1:{} ({})",
                        status.port.unwrap_or(0),
                        if status.gpu { "GPU" } else { "CPU" }
                    ),
                    error: false,
                },
                Err(error) => SettingsEvent::Message {
                    text: format!("Could not start embedding server: {error}"),
                    error: true,
                },
            };
            handle.server_action.store(false, Ordering::SeqCst);
            handle.send_settings(event);
            handle.settings_snapshot();
        });
    }

    pub fn stop_embedding_server(&self) {
        if self.server_action.swap(true, Ordering::SeqCst) {
            self.send_settings(SettingsEvent::Message {
                text: "Embedding server action is already running".to_owned(),
                error: false,
            });
            self.settings_snapshot();
            return;
        }

        let handle = self.clone();
        self.runtime.spawn(async move {
            let stopped = handle.infer.stop().await;
            handle.server_action.store(false, Ordering::SeqCst);
            handle.send_settings(SettingsEvent::Message {
                text: if stopped {
                    "Embedding server stopped".to_owned()
                } else {
                    "Embedding server was not running".to_owned()
                },
                error: false,
            });
            handle.settings_snapshot();
        });
    }

    pub fn restart_vlm_server(&self) {
        if self.vlm_server_action.swap(true, Ordering::SeqCst) {
            self.send_settings(SettingsEvent::Message {
                text: "VLM server action is already running".to_owned(),
                error: false,
            });
            self.settings_snapshot();
            return;
        }

        let handle = self.clone();
        self.runtime.spawn(async move {
            let event = match handle.vlm.restart().await {
                Ok(status) => SettingsEvent::Message {
                    text: format!(
                        "VLM server started on 127.0.0.1:{} ({})",
                        status.port.unwrap_or(0),
                        if status.gpu { "GPU" } else { "CPU" }
                    ),
                    error: false,
                },
                Err(error) => SettingsEvent::Message {
                    text: format!("Could not start VLM server: {error}"),
                    error: true,
                },
            };
            handle.vlm_server_action.store(false, Ordering::SeqCst);
            handle.send_settings(event);
            handle.settings_snapshot();
        });
    }

    pub fn stop_vlm_server(&self) {
        if self.vlm_server_action.swap(true, Ordering::SeqCst) {
            self.send_settings(SettingsEvent::Message {
                text: "VLM server action is already running".to_owned(),
                error: false,
            });
            self.settings_snapshot();
            return;
        }

        let handle = self.clone();
        self.runtime.spawn(async move {
            let stopped = handle.vlm.stop().await;
            handle.vlm_server_action.store(false, Ordering::SeqCst);
            handle.send_settings(SettingsEvent::Message {
                text: if stopped {
                    "VLM server stopped".to_owned()
                } else {
                    "VLM server was not running".to_owned()
                },
                error: false,
            });
            handle.settings_snapshot();
        });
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

    /// Copy text without restoring focus or injecting a paste. Used by the
    /// manager's explicit Copy action and the text preview.
    pub fn copy_text(&self, text: String) {
        self.mark_written(&text);
        let handle = self.clone();
        self.runtime.spawn(async move {
            if let Err(error) = handle.set_clipboard_text(&text).await {
                eprintln!("clipshot: copy via extension failed: {error}");
            }
        });
    }

    /// Copy image bytes to the clipboard through the extension. A full original
    /// keeps its bytes/format so the manager dedupes it; an older extension that
    /// lacks `SetClipboardImageMime` gets a PNG fallback instead of a broken
    /// MIME. This is a normal clipboard copy: the manager will observe it.
    pub fn copy_image(&self, image: Vec<u8>, mime: &'static str) {
        let handle = self.clone();
        self.runtime.spawn(async move {
            let result: anyhow::Result<()> = async {
                if mime == "image/png" {
                    return handle.set_clipboard_image(&image).await;
                }
                match handle.set_clipboard_image_mime(&image, mime).await {
                    Ok(()) => Ok(()),
                    Err(error) => {
                        // The resident extension may still be the pre-1.6.2
                        // build until the next logout. Convert instead of
                        // advertising the wrong MIME.
                        eprintln!(
                            "clipshot: image MIME path unavailable ({error}); converting to PNG"
                        );
                        let bytes = image.clone();
                        let png = tokio::task::spawn_blocking(move || {
                            crate::image_edit::png_from_memory(&bytes)
                        })
                        .await
                        .map_err(|error| anyhow::anyhow!("PNG fallback task failed: {error}"))?
                        .map_err(anyhow::Error::msg)?;
                        handle.set_clipboard_image(&png).await
                    }
                }
            }
            .await;

            match result {
                Ok(()) => handle.send(UiCommand::Toast("Image copied".to_owned())),
                Err(error) => {
                    eprintln!("clipshot: copy image failed: {error}");
                    handle.send(UiCommand::Toast("Could not copy image".to_owned()));
                }
            }
        });
    }

    pub fn toast(&self, text: impl Into<String>) {
        self.send(UiCommand::Toast(text.into()));
    }

    fn mark_written(&self, text: &str) {
        if let Ok(mut slot) = self.last_written.lock() {
            // Keep only a hash: the copied text may be a secret and must not
            // stay resident in the app after the clipboard write finishes.
            *slot = Some((crate::db::sha256_hex(text.as_bytes()), Instant::now()));
        }
    }

    /// True when this value is the one clipshot just wrote to the clipboard.
    /// The slot is cleared either way so a later genuine copy is not lost.
    fn is_self_write(&self, text: &str) -> bool {
        let Ok(mut slot) = self.last_written.lock() else {
            return false;
        };
        let Some((hash, at)) = slot.as_ref() else {
            return false;
        };
        let incoming = crate::db::sha256_hex(text.as_bytes());
        let matched = hash == &incoming && at.elapsed() < Duration::from_secs(2);
        *slot = None;
        matched
    }

    async fn save_and_copy_screenshot(
        &self,
        mode: CaptureMode,
        bytes: Vec<u8>,
    ) -> anyhow::Result<()> {
        let (width, height) = crate::image_edit::dimensions_from_memory(&bytes).unwrap_or((0, 0));
        let timestamp = self
            .db
            .local_timestamp()
            .unwrap_or_else(|| "unknown-time".to_owned());

        let saved = save_screenshot(&self.paths, &bytes, &timestamp);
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

        if let Err(error) = self.show_screenshot_feedback(&bytes).await {
            eprintln!("clipshot: screenshot feedback failed: {error}");
        }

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
        self.mark_written(&text);
        self.set_clipboard_text(&text).await?;
        if let Err(error) = self.play_ocr_feedback().await {
            eprintln!("clipshot: OCR feedback failed: {error}");
        }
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
        let sha256 = crate::db::sha256_hex(&bytes);

        // Decode once, then reuse the pixels for the thumbnail and OCR. A
        // corrupt or unsupported payload fails before the managed copy is
        // written, so it cannot leave an orphan file.
        let worker_bytes = bytes.clone();
        let paths = self.paths.clone();
        let (thumbnail, text, ocr_ms) = tokio::task::spawn_blocking(
            move || -> anyhow::Result<(Vec<u8>, Option<String>, u128)> {
                let image = image::load_from_memory(&worker_bytes)
                    .context("decoding clipboard image")?
                    .to_rgb8();
                let thumbnail = make_thumbnail_from_rgb(&image)?;
                let ocr_started = Instant::now();
                let text = match crate::ocr::recognize_image(&paths, image) {
                    Ok(text) if !text.trim().is_empty() => Some(text),
                    Ok(_) => None,
                    Err(error) => {
                        eprintln!("clipshot: OCR unavailable: {error}");
                        None
                    }
                };
                Ok((thumbnail, text, ocr_started.elapsed().as_millis()))
            },
        )
        .await
        .map_err(|error| anyhow::anyhow!("thumbnail/OCR task failed: {error}"))??;

        let stored = self.store_clipboard_image(&sha256, &bytes, format)?;
        let path = stored.path;
        let mime = stored.mime;

        let source = if source_app.is_empty() {
            None
        } else {
            Some(source_app)
        };
        let path_text = path.to_string_lossy().into_owned();
        let (id, is_new) = match self.db.insert_image(
            &sha256,
            Some(&thumbnail),
            text.as_deref(),
            source,
            Some(&path_text),
        ) {
            Ok(row) => row,
            Err(error) => {
                remove_managed_image(&self.paths, &path_text);
                return Err(error);
            }
        };

        eprintln!(
            "clipshot: stored clipboard image {id} (new={is_new}, format={format}, {mime}, bytes={}, ocr={}, ocr_ms={ocr_ms}, ingest_ms={})",
            bytes.len(),
            text.is_some(),
            started.elapsed().as_millis()
        );

        if is_new || !self.db.has_vector(id)? {
            self.embed_image_item(id, bytes, mime, text);
        }
        self.prune_images();
        if self.captions_enabled() {
            self.notify_caption_worker();
        }
        self.send(UiCommand::Refresh);
        Ok(())
    }

    /// Keep an independent, byte-for-byte copy of the clipboard image. The
    /// original format and extension are preserved; no hardlinks.
    fn store_clipboard_image(
        &self,
        sha256: &str,
        bytes: &[u8],
        declared_format: &str,
    ) -> anyhow::Result<StoredImage> {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        let (extension, mime) = image_kind(bytes, declared_format)?;
        let dir = self.paths.images_dir();
        std::fs::create_dir_all(&dir)?;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));

        let path = dir.join(format!("{sha256}.{extension}"));
        let complete = path
            .metadata()
            .map(|metadata| metadata.len() == bytes.len() as u64)
            .unwrap_or(false);
        if complete {
            return Ok(StoredImage { path, mime });
        }

        // Write and fsync a private temporary file, then rename it into place.
        // A crash or a failed write cannot leave a partial file that later
        // looks like a valid managed copy.
        let temporary = dir.join(format!("{sha256}.{extension}.tmp"));
        let write = (|| -> anyhow::Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&temporary)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(error) = write {
            let _ = std::fs::remove_file(&temporary);
            return Err(error);
        }
        if let Err(error) = std::fs::rename(&temporary, &path) {
            let _ = std::fs::remove_file(&temporary);
            return Err(error.into());
        }
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        Ok(StoredImage { path, mime })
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

        if count > MAX_IMAGE_ITEMS || bytes > MAX_IMAGE_STORE_BYTES {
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

        self.remove_orphan_images();
    }

    /// Delete managed files no row references. A failed thumbnail/insert or a
    /// crash between write and commit would otherwise leak storage forever.
    fn remove_orphan_images(&self) {
        let Ok(rows) = self.db.image_rows() else {
            return;
        };
        let referenced: HashSet<std::path::PathBuf> = rows
            .iter()
            .filter_map(|row| row.path.as_deref())
            .map(std::path::PathBuf::from)
            .collect();

        let Ok(entries) = std::fs::read_dir(self.paths.images_dir()) else {
            return;
        };
        let mut removed = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if !entry
                .file_type()
                .map(|kind| kind.is_file())
                .unwrap_or(false)
            {
                continue;
            }
            if path.extension().and_then(|extension| extension.to_str()) == Some("tmp") {
                continue;
            }
            if !managed_image_name(&path) {
                continue;
            }
            if referenced.contains(&path) {
                continue;
            }
            if std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        if removed > 0 {
            eprintln!("clipshot: removed {removed} unreferenced image file(s)");
        }
    }

    pub fn forget(&self, id: i64) -> anyhow::Result<()> {
        self.forget_many(&[id])
    }

    pub fn forget_many(&self, ids: &[i64]) -> anyhow::Result<()> {
        let paths = self.db.forget_many(ids)?;
        for id in ids {
            self.clear_embedding(*id);
        }
        if let Ok(mut attempted) = self.caption_attempted.lock() {
            for id in ids {
                attempted.remove(id);
            }
        }
        for path in paths {
            remove_managed_image(&self.paths, &path);
        }
        Ok(())
    }

    fn embed_image_item(&self, id: i64, bytes: Vec<u8>, mime: String, text: Option<String>) {
        self.begin_embedding(id);
        let db = self.db.clone();
        let infer = self.infer.clone();
        let handle = self.clone();
        self.runtime.spawn(async move {
            match infer.embed_image(&bytes, &mime).await {
                Ok(vector) => match db.set_vector(id, &vector) {
                    Ok(()) => finish_embedding_task(&db, &handle, id, EmbeddingState::Ready),
                    Err(error) => {
                        eprintln!("clipshot: storing image vector failed: {error}");
                        finish_embedding_task(&db, &handle, id, EmbeddingState::Failed);
                    }
                },
                Err(error) => {
                    eprintln!("clipshot: image embedding unavailable ({error}); using OCR text");
                    let Some(text) = text else {
                        finish_embedding_task(&db, &handle, id, EmbeddingState::Failed);
                        return;
                    };
                    match infer.embed_document(&text).await {
                        Ok(vector) => match db.set_vector(id, &vector) {
                            Ok(()) => {
                                finish_embedding_task(&db, &handle, id, EmbeddingState::Ready)
                            }
                            Err(error) => {
                                eprintln!("clipshot: storing OCR fallback vector failed: {error}");
                                finish_embedding_task(&db, &handle, id, EmbeddingState::Failed);
                            }
                        },
                        Err(error) => {
                            eprintln!("clipshot: text embedding failed: {error}");
                            finish_embedding_task(&db, &handle, id, EmbeddingState::Failed);
                        }
                    }
                }
            }
        });
    }

    async fn set_clipboard_text(&self, text: &str) -> anyhow::Result<()> {
        extension_call("SetClipboardText", &(text.to_owned(),)).await
    }

    async fn set_clipboard_image(&self, image: &[u8]) -> anyhow::Result<()> {
        extension_call("SetClipboardImage", &(image.to_vec(),)).await
    }

    async fn set_clipboard_image_mime(&self, image: &[u8], mime: &str) -> anyhow::Result<()> {
        extension_call("SetClipboardImageMime", &(image.to_vec(), mime.to_owned())).await
    }

    /// Ask the extension to play the shutter sound and show a short preview.
    async fn show_screenshot_feedback(&self, png: &[u8]) -> anyhow::Result<()> {
        extension_call("ScreenshotFeedback", &(png.to_vec(),)).await
    }

    /// Ask the extension to play a short confirmation sound after OCR text has
    /// been stored and copied to the clipboard.
    async fn play_ocr_feedback(&self) -> anyhow::Result<()> {
        extension_call("OcrFeedback", &()).await
    }

    pub async fn search(
        &self,
        query: &str,
        limit: u32,
    ) -> anyhow::Result<Vec<(String, String, f64)>> {
        let results =
            crate::search::hybrid(&self.db, &self.infer, query, limit, self.captions_enabled())
                .await?;
        Ok(results
            .into_iter()
            .map(|(item, score)| (item.id.to_string(), item.display_text(), score))
            .collect())
    }

    /// Used by the GTK search entry: run semantic search off the main thread and
    /// post the results back with a generation tag so stale answers are ignored.
    pub fn request_search(
        &self,
        query: String,
        kind: Option<String>,
        pinned_only: bool,
        generation: u64,
    ) {
        let handle = self.clone();
        self.runtime.spawn(async move {
            match handle
                .search_items(&query, 100, kind.as_deref(), pinned_only)
                .await
            {
                Ok(items) => {
                    let _ = handle
                        .tx
                        .send(UiCommand::SearchResults { generation, items });
                }
                Err(error) => {
                    eprintln!("clipshot: search failed: {error}");
                    let _ = handle.tx.send(UiCommand::SearchFailed { generation });
                }
            }
        });
    }

    async fn search_items(
        &self,
        query: &str,
        limit: u32,
        kind: Option<&str>,
        pinned_only: bool,
    ) -> anyhow::Result<Vec<Item>> {
        Ok(crate::search::hybrid_filtered(
            &self.db,
            &self.infer,
            query,
            limit,
            kind,
            pinned_only,
            self.captions_enabled(),
        )
        .await?
        .into_iter()
        .map(|(item, _)| item)
        .collect())
    }

    fn embed_item(&self, id: i64, text: String) {
        self.begin_embedding(id);
        let db = self.db.clone();
        let infer = self.infer.clone();
        let handle = self.clone();
        self.runtime.spawn(async move {
            match infer.embed_document(&text).await {
                Ok(vector) => match db.set_vector(id, &vector) {
                    Ok(()) => finish_embedding_task(&db, &handle, id, EmbeddingState::Ready),
                    Err(error) => {
                        eprintln!("clipshot: storing vector for item {id} failed: {error}");
                        finish_embedding_task(&db, &handle, id, EmbeddingState::Failed);
                    }
                },
                Err(error) => {
                    eprintln!("clipshot: embedding item {id} unavailable: {error}");
                    finish_embedding_task(&db, &handle, id, EmbeddingState::Failed);
                }
            }
        });
    }

    pub fn db(&self) -> &Arc<Db> {
        &self.db
    }
}

/// Embed one row for a reindex/backfill, preferring the managed image bytes
/// and falling back to stored text/OCR when the image is gone or unreadable.
pub async fn embed_reindex_item(infer: &Infer, item: &ReindexItem) -> anyhow::Result<Vec<f32>> {
    if item.kind == "image" {
        if let Some(path) = item.path.as_deref() {
            match std::fs::read(path) {
                Ok(bytes) => match image_kind(&bytes, "") {
                    Ok((_, mime)) => match infer.embed_image(&bytes, &mime).await {
                        Ok(vector) => return Ok(vector),
                        Err(error) => eprintln!(
                            "clipshot: indexing image {} embedding failed ({error}); using OCR text",
                            item.id
                        ),
                    },
                    Err(error) => eprintln!(
                        "clipshot: indexing image {} is unreadable ({error}); using OCR text",
                        item.id
                    ),
                },
                Err(error) => eprintln!(
                    "clipshot: could not read image {} for indexing ({error}); using OCR text",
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

/// Call a method on the extension service that returns no value.
async fn extension_call<B>(method: &str, body: &B) -> anyhow::Result<()>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    extension_request::<(), B>(method, body).await
}

/// Call a method on the extension service and deserialize its reply.
async fn extension_request<R, B>(method: &str, body: &B) -> anyhow::Result<R>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
    R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
{
    let connection = zbus::connection::Builder::session()?
        .method_timeout(Duration::from_secs(30))
        .build()
        .await?;
    let proxy = zbus::Proxy::new(
        &connection,
        crate::EXT_SERVICE,
        crate::EXT_PATH,
        crate::EXT_IFACE,
    )
    .await?;
    Ok(proxy.call(method, body).await?)
}

/// Resolve an embedding task without leaving a stale "indexing" entry when the
/// row was forgotten while the model was still working.
fn finish_embedding_task(db: &Db, handle: &AppHandle, id: i64, state: EmbeddingState) {
    if db.item_exists(id).unwrap_or(false) {
        handle.finish_embedding(id, state);
    } else {
        handle.clear_embedding(id);
    }
}

fn save_screenshot(
    paths: &Paths,
    bytes: &[u8],
    timestamp: &str,
) -> anyhow::Result<std::path::PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let dir = paths.screenshots_dir();
    std::fs::create_dir_all(&dir)?;
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));

    // Keep the ISO timestamp; add a counter only if two captures share a second.
    // `create_new` makes the collision check atomic.
    let mut path = dir.join(format!("clipshot-{timestamp}.png"));
    let mut counter = 2;
    let mut file = loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => break file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                path = dir.join(format!("clipshot-{timestamp}-{counter}.png"));
                counter += 1;
            }
            Err(error) => return Err(error.into()),
        }
    };

    if let Err(error) = file.write_all(bytes) {
        let _ = std::fs::remove_file(&path);
        return Err(error.into());
    }
    Ok(path)
}

struct StoredImage {
    path: std::path::PathBuf,
    mime: String,
}

/// Preserve the clipboard image's real format. The declared MIME is only a
/// fallback when the bytes cannot be sniffed.
fn image_kind(bytes: &[u8], declared_format: &str) -> anyhow::Result<(&'static str, String)> {
    use image::ImageFormat;

    let (extension, mime) = match image::guess_format(bytes) {
        Ok(ImageFormat::Png) => ("png", "image/png"),
        Ok(ImageFormat::Jpeg) => ("jpg", "image/jpeg"),
        Ok(ImageFormat::WebP) => ("webp", "image/webp"),
        Ok(ImageFormat::Bmp) => ("bmp", "image/bmp"),
        Ok(other) => bail!("unsupported clipboard image format {other:?}"),
        Err(_) => match declared_format {
            "image/png" => ("png", "image/png"),
            "image/jpeg" => ("jpg", "image/jpeg"),
            "image/webp" => ("webp", "image/webp"),
            "image/bmp" => ("bmp", "image/bmp"),
            other => bail!("unsupported clipboard image MIME {other}"),
        },
    };

    Ok((extension, mime.to_owned()))
}

fn managed_size(paths: &Paths, path: Option<&str>) -> u64 {
    path.filter(|path| std::path::Path::new(path).starts_with(paths.images_dir()))
        .and_then(|path| std::fs::metadata(path).ok())
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}

/// Only files clipshot itself names (`<64 hex>.<ext>`) are eligible for
/// orphan cleanup. A user-saved file in the images directory is left alone.
fn managed_image_name(path: &std::path::Path) -> bool {
    let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
        return false;
    };
    let valid_stem = stem.len() == 64 && stem.bytes().all(|byte| byte.is_ascii_hexdigit());
    let valid_extension = matches!(
        path.extension().and_then(|extension| extension.to_str()),
        Some("png" | "jpg" | "jpeg" | "webp" | "bmp")
    );
    valid_stem && valid_extension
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

fn make_thumbnail_from_rgb(image: &image::RgbImage) -> anyhow::Result<Vec<u8>> {
    let thumbnail = image::imageops::thumbnail(image, 320, 320);
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(thumbnail).write_to(
        &mut std::io::Cursor::new(&mut out),
        image::ImageFormat::WebP,
    )?;
    Ok(out)
}

async fn call_extension_paste(text: &str) -> anyhow::Result<()> {
    extension_call("Paste", &(text.to_owned(),)).await
}

async fn ingest_clipboard(handle: &AppHandle, source_app: String) -> anyhow::Result<()> {
    let formats: Vec<String> = extension_request("GetClipboardFormats", &()).await?;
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
        let bytes: Vec<u8> = extension_request("GetClipboardData", &(format.to_owned(),)).await?;
        if bytes.is_empty() {
            // No image bytes; a text representation may still be available.
        } else if bytes.len() > handle.max_image_bytes() {
            eprintln!(
                "clipshot: dropped clipboard image ({} bytes exceeds {} limit)",
                bytes.len(),
                handle.max_image_bytes()
            );
            return Ok(());
        } else if let Err(error) = image_kind(&bytes, format) {
            // An SVG or another unsupported image may still offer a useful
            // text representation; fall through instead of dropping the copy.
            eprintln!("clipshot: unsupported clipboard image ({error}); trying text");
        } else {
            handle
                .ingest_clipboard_image(bytes, format, &source_app)
                .await?;
            return Ok(());
        }
    }

    let Some(format) = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"]
        .iter()
        .find(|candidate| formats.iter().any(|format| format == *candidate))
        .map(|format| (*format).to_owned())
    else {
        return Ok(());
    };

    let bytes: Vec<u8> = extension_request("GetClipboardData", &(format,)).await?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if text.trim().is_empty() {
        return Ok(());
    }

    if handle.is_self_write(&text) {
        return Ok(());
    }

    if let Some(reason) = handle.should_drop(&text, source) {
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
    fn idle_timeout_is_saved_and_applied() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!(
            "clipshot-idle-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let paths = Paths {
            data_dir: root.join("data"),
            config_dir: root.join("config"),
            cache_dir: root.join("cache"),
            runtime_dir: root.join("runtime"),
            model_dir: root.join("models"),
            db_path: root.join("data/clip.db"),
            config_path: root.join("config/clipshot/config.json"),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let config = crate::secrets::Config::default();
        let filter = SecretFilter::new(&config).unwrap();
        let handle = AppHandle::new(
            tx,
            Arc::new(Db::open_in_memory().unwrap()),
            Arc::new(paths.clone()),
            filter,
            Arc::new(Infer::new(paths.clone())),
            Arc::new(Vlm::new(paths.clone())),
            runtime.handle().clone(),
        );

        handle.set_idle_minutes(7).unwrap();
        assert_eq!(handle.idle_minutes(), 7);
        handle.mark_written("clipshot self write");
        assert!(handle.is_self_write("clipshot self write"));
        assert!(!handle.is_self_write("clipshot self write"));
        assert!(!handle.is_self_write("unrelated text"));

        handle
            .set_filter_enabled(FilterKind::ApiKeys, false)
            .unwrap();
        assert_eq!(
            handle.should_drop("token sk-abcdefghijklmnop1234", None),
            None
        );
        let saved = crate::secrets::load_config(&paths.config_path).unwrap();
        assert!(!saved.filter_api_keys);

        handle
            .set_excluded_apps(vec![
                " KeePassXC ".to_owned(),
                "keepassxc".to_owned(),
                String::new(),
            ])
            .unwrap();
        let saved = crate::secrets::load_config(&paths.config_path).unwrap();
        assert_eq!(saved.excluded_apps, vec!["KeePassXC".to_owned()]);
        let saved = crate::secrets::load_config(&paths.config_path).unwrap();
        assert_eq!(saved.llama_idle_minutes, 7);
        assert_eq!(
            std::fs::metadata(&paths.config_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn thumbnail_encodes_to_nonempty_webp() {
        let image = image::RgbImage::from_fn(120, 60, |x, y| {
            image::Rgb([(x % 255) as u8, (y % 255) as u8, 80])
        });

        let thumbnail = make_thumbnail_from_rgb(&image).unwrap();
        assert!(!thumbnail.is_empty());
        let decoded = image::load_from_memory(&thumbnail).unwrap();
        assert!(decoded.width() <= 320 && decoded.height() <= 320);
    }

    #[test]
    fn image_kind_sniffs_the_real_format() {
        let image = image::RgbImage::from_fn(8, 8, |x, y| {
            image::Rgb([(x * 30) as u8, (y * 30) as u8, 90])
        });
        let mut png = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let mut jpeg = Vec::new();
        image
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();

        assert_eq!(image_kind(&png, "image/jpeg").unwrap().0, "png");
        assert_eq!(image_kind(&jpeg, "image/png").unwrap().0, "jpg");
        assert_eq!(image_kind(&jpeg, "image/png").unwrap().1, "image/jpeg");
        assert!(image_kind(b"not an image", "image/svg+xml").is_err());
    }

    #[test]
    fn orphan_cleanup_only_targets_manager_owned_names() {
        let sha = "a".repeat(64);
        assert!(managed_image_name(std::path::Path::new(&format!(
            "/tmp/{sha}.png"
        ))));
        assert!(managed_image_name(std::path::Path::new(&format!(
            "/tmp/{sha}.webp"
        ))));
        assert!(!managed_image_name(std::path::Path::new(
            "/tmp/user-saved.png"
        )));
        assert!(!managed_image_name(std::path::Path::new(&format!(
            "/tmp/{sha}.txt"
        ))));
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
        self.handle.runtime.spawn(async move {
            // Pulls are serialised: a second copy must not run OCR against the
            // same clipboard while the first is still being stored.
            let _guard = handle.ingest_lock.lock().await;
            if handle.paused() {
                return;
            }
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
