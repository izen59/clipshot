use std::future::Future;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use crate::paths::Paths;

pub const EMBED_DIM: usize = 256;

#[derive(Debug, Clone)]
pub struct ServerStatus {
    pub running: bool,
    pub pid: Option<u32>,
    pub port: Option<u16>,
    pub healthy: Option<bool>,
    pub gpu: bool,
}

/// Shared lifecycle for the embedding and VLM `llama-server` children.
///
/// Both models need the same rules: start lazily, restart a dead child, expose
/// a health-checked status, and stop without leaving a zombie. Keeping that in
/// one place makes the two callers small and consistent.
pub(crate) struct ManagedServer {
    slot: Mutex<Option<LlamaChild>>,
}

pub(crate) struct LlamaChild {
    child: Child,
    port: u16,
}

impl ManagedServer {
    pub(crate) const fn new() -> Self {
        Self {
            slot: Mutex::const_new(None),
        }
    }

    /// Return the live child's port, starting one with `start` if needed.
    /// The start future is only polled while the slot is empty.
    pub(crate) async fn ensure<F>(&self, start: F) -> Result<u16>
    where
        F: Future<Output = Result<LlamaChild>>,
    {
        let mut guard = self.slot.lock().await;
        if let Some(server) = guard.as_mut() {
            if server.child.try_wait()?.is_none() {
                return Ok(server.port);
            }
            // The child died; drop it and start a fresh one below.
            *guard = None;
        }

        let server = start.await?;
        let port = server.port;
        *guard = Some(server);
        Ok(port)
    }

    /// Snapshot of the child process without starting it.
    pub(crate) async fn status(&self) -> ServerStatus {
        let mut guard = self.slot.lock().await;
        if let Some(server) = guard.as_mut() {
            match server.child.try_wait() {
                Ok(None) => {
                    return ServerStatus {
                        running: true,
                        pid: server.child.id(),
                        port: Some(server.port),
                        healthy: None,
                        gpu: gpu_present(),
                    };
                }
                Ok(Some(_)) => {}
                Err(error) => eprintln!("clipshot: llama-server status failed: {error}"),
            }
            *guard = None;
        }

        ServerStatus {
            running: false,
            pid: None,
            port: None,
            healthy: None,
            gpu: gpu_present(),
        }
    }

    /// Check the running server's `/health` endpoint. A stopped server is a
    /// valid state, not an error; it starts on the next request.
    pub(crate) async fn health(&self, client: &reqwest::Client) -> Result<ServerStatus> {
        let mut status = self.status().await;
        let Some(port) = status.port else {
            return Ok(status);
        };

        let url = format!("http://127.0.0.1:{port}/health");
        match tokio::time::timeout(Duration::from_secs(2), client.get(&url).send()).await {
            Ok(Ok(response)) => status.healthy = Some(response.status().is_success()),
            Ok(Err(error)) => {
                eprintln!("clipshot: llama-server health request failed: {error}");
                status.healthy = Some(false);
            }
            Err(_) => {
                eprintln!("clipshot: llama-server health check timed out");
                status.healthy = Some(false);
            }
        }
        Ok(status)
    }

    /// Stop any current child and start a fresh one. Doubles as "start" when
    /// the server is currently stopped.
    pub(crate) async fn restart<F>(&self, start: F) -> Result<ServerStatus>
    where
        F: Future<Output = Result<LlamaChild>>,
    {
        let mut guard = self.slot.lock().await;
        stop_child(guard.take()).await;

        let server = start.await?;
        let status = ServerStatus {
            running: true,
            pid: server.child.id(),
            port: Some(server.port),
            healthy: Some(true),
            gpu: gpu_present(),
        };
        *guard = Some(server);
        Ok(status)
    }

    /// Stop the child unless `should_keep` returns true while the slot is
    /// locked. Used by the idle monitors so a request cannot slip in between
    /// the idle check and the stop.
    pub(crate) async fn stop_guarded(&self, should_keep: impl FnOnce() -> bool) -> bool {
        let mut guard = self.slot.lock().await;
        if should_keep() {
            return false;
        }
        let was_running = guard.is_some();
        stop_child(guard.take()).await;
        was_running
    }

    /// Stop the child to release RAM/VRAM. The next request starts a new one.
    pub(crate) async fn stop(&self) -> bool {
        let mut guard = self.slot.lock().await;
        stop_child(guard.take()).await.is_some()
    }
}

async fn stop_child(server: Option<LlamaChild>) -> Option<LlamaChild> {
    if let Some(mut server) = server {
        let _ = server.child.start_kill();
        let _ = server.child.wait().await;
        Some(server)
    } else {
        None
    }
}

/// Spawn a llama-server child with its log file wired to stdout/stderr.
pub(crate) fn spawn_with_log(
    command: &mut Command,
    log_path: &Path,
    program: &Path,
) -> Result<Child> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let log = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(log_path)
        .with_context(|| format!("creating {}", log_path.display()))?;
    let _ = log.set_permissions(std::fs::Permissions::from_mode(0o600));
    let log_err = log.try_clone()?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err))
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("spawning {}", program.display()))
}

/// Poll `/health` until the child answers or exits/times out.
pub(crate) async fn await_health(
    mut child: Child,
    port: u16,
    attempts: u32,
    timeout_message: &str,
    log_path: &Path,
) -> Result<LlamaChild> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(1))
        .build()?;
    let health = format!("http://127.0.0.1:{port}/health");
    let deadline = Instant::now() + Duration::from_millis(u64::from(attempts) * 100);

    loop {
        if let Some(status) = child.try_wait()? {
            bail!(
                "llama-server exited during startup ({status}); see {}",
                log_path.display()
            );
        }
        if Instant::now() >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let request = client.get(&health).send();
        if let Ok(Ok(response)) =
            tokio::time::timeout(remaining.min(Duration::from_secs(1)), request).await
        {
            if response.status().is_success() {
                return Ok(LlamaChild { child, port });
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let _ = child.start_kill();
    let _ = child.wait().await;
    bail!("{timeout_message}; see {}", log_path.display())
}

pub fn document_input(text: &str) -> String {
    format!("title: none | text: {text}")
}

pub fn query_input(text: &str) -> String {
    format!("task: search result | query: {text}")
}

#[derive(Debug, Clone)]
pub struct LlamaStatus {
    pub binary: Option<PathBuf>,
    pub embedder: PathBuf,
    pub mmproj: PathBuf,
    pub ready: bool,
    pub image_ready: bool,
}

pub fn find_llama_server(paths: &Paths) -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("CLIPSHOT_LLAMA_SERVER").map(PathBuf::from) {
        if is_executable(&explicit) {
            return Some(explicit);
        }
    }

    for candidate in [
        paths.llama_wrapper(),
        paths.data_dir.join("llama/llama-server"),
    ] {
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }

    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join("llama-server"))
        .find(|candidate| is_executable(candidate))
}

pub fn status(paths: &Paths) -> LlamaStatus {
    let binary = find_llama_server(paths);
    let embedder = paths.embedder();
    let mmproj = paths.embedder_mmproj();
    let ready = binary.is_some() && embedder.is_file();
    let image_ready = ready && mmproj.is_file();

    LlamaStatus {
        binary,
        embedder,
        mmproj,
        ready,
        image_ready,
    }
}

fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

pub struct Infer {
    paths: Paths,
    client: reqwest::Client,
    server: ManagedServer,
    idle_minutes: AtomicU64,
    last_activity: StdMutex<Instant>,
    active_requests: AtomicUsize,
}

/// Keeps an in-flight embedding request visible to the idle monitor and
/// refreshes the activity timestamp when it finishes.
struct ActiveRequest<'a> {
    infer: &'a Infer,
}

impl Drop for ActiveRequest<'_> {
    fn drop(&mut self) {
        self.infer.active_requests.fetch_sub(1, Ordering::SeqCst);
        self.infer.touch();
    }
}

impl Infer {
    pub fn new(paths: Paths) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_default();
        Self {
            paths,
            client,
            server: ManagedServer::new(),
            idle_minutes: AtomicU64::new(10),
            last_activity: StdMutex::new(Instant::now()),
            active_requests: AtomicUsize::new(0),
        }
    }

    pub fn idle_minutes(&self) -> u64 {
        self.idle_minutes.load(Ordering::SeqCst)
    }

    pub fn set_idle_minutes(&self, minutes: u64) {
        self.idle_minutes.store(minutes, Ordering::SeqCst);
        self.touch();
    }

    fn touch(&self) {
        if let Ok(mut last) = self.last_activity.lock() {
            *last = Instant::now();
        }
    }

    /// Stop the child if it has been idle long enough and no embedding request
    /// is in flight. Returns true when this call stopped the server.
    pub async fn sleep_if_idle(&self) -> bool {
        let minutes = self.idle_minutes();
        if minutes == 0 || self.active_requests.load(Ordering::SeqCst) > 0 {
            return false;
        }

        let idle = self
            .last_activity
            .lock()
            .map(|last| last.elapsed())
            .unwrap_or_default();
        if idle < Duration::from_secs(minutes.saturating_mul(60)) {
            return false;
        }

        let stopped = self
            .server
            .stop_guarded(|| self.active_requests.load(Ordering::SeqCst) > 0)
            .await;
        if stopped {
            eprintln!("clipshot: embedding server slept after {minutes} idle minute(s)");
        }
        stopped
    }

    pub async fn embed_document(&self, text: &str) -> Result<Vec<f32>> {
        self.embed_with_prefix(&document_input(text)).await
    }

    pub async fn embed_query(&self, text: &str) -> Result<Vec<f32>> {
        self.embed_input(serde_json::json!(query_input(text))).await
    }

    /// EmbeddingGemma-2 accepts image parts only when nested under `content`;
    /// putting the parts directly in `input` returns HTTP 400.
    pub async fn embed_image(&self, bytes: &[u8], mime: &str) -> Result<Vec<f32>> {
        let encoded = base64(bytes);
        self.embed_input(serde_json::json!([{
            "content": [{
                "type": "image_url",
                "image_url": {"url": format!("data:{mime};base64,{encoded}")}
            }]
        }]))
        .await
    }

    async fn embed_with_prefix(&self, input: &str) -> Result<Vec<f32>> {
        self.embed_input(serde_json::json!(input)).await
    }

    async fn embed_input(&self, input: serde_json::Value) -> Result<Vec<f32>> {
        self.active_requests.fetch_add(1, Ordering::SeqCst);
        self.touch();
        let _active = ActiveRequest { infer: self };

        let port = self.ensure_server().await?;
        let response = self
            .client
            .post(format!("http://127.0.0.1:{port}/v1/embeddings"))
            .json(&serde_json::json!({
                "model": "embeddinggemma-2",
                "input": input,
            }))
            .send()
            .await
            .context("calling llama-server /v1/embeddings")?;

        if !response.status().is_success() {
            // Never include the response body: llama-server can echo request
            // content in validation errors, which may be clipboard text.
            bail!("embedding request failed ({})", response.status());
        }

        let body: serde_json::Value = response.json().await?;
        let values = body["data"][0]["embedding"]
            .as_array()
            .context("embedding response missing data[0].embedding")?;

        let mut vector: Vec<f32> = values
            .iter()
            .map(|value| value.as_f64().unwrap_or(0.0) as f32)
            .collect();

        if vector.len() < EMBED_DIM {
            bail!("embedding dimension {} is below {EMBED_DIM}", vector.len());
        }
        vector.truncate(EMBED_DIM);
        normalize(&mut vector)?;
        Ok(vector)
    }

    async fn ensure_server(&self) -> Result<u16> {
        self.server.ensure(start_server(&self.paths)).await
    }

    /// Snapshot of the child process without starting it.
    pub async fn server_status(&self) -> ServerStatus {
        self.server.status().await
    }

    /// Check the running server's `/health` endpoint. A stopped server is a
    /// valid state, not an error; it starts on the next embedding request.
    pub async fn health(&self) -> Result<ServerStatus> {
        self.server.health(&self.client).await
    }

    /// Stop any current child and start a fresh one. This doubles as "start"
    /// when the server is currently stopped.
    pub async fn restart(&self) -> Result<ServerStatus> {
        let status = self.server.restart(start_server(&self.paths)).await?;
        self.touch();
        Ok(status)
    }

    /// Stop the child to release RAM/VRAM. The next embedding starts a new one.
    pub async fn stop(&self) -> bool {
        self.server.stop().await
    }
}

async fn start_server(paths: &Paths) -> Result<LlamaChild> {
    let binary =
        find_llama_server(paths).context("llama-server not found; run scripts/fetch-llama.sh")?;
    let model = paths.embedder();
    if !model.is_file() {
        bail!("embedder model missing: {}", model.display());
    }

    let port = free_port()?;
    let log_path = paths.data_dir.join("llama-embed.log");

    let gpu = gpu_present();
    eprintln!(
        "clipshot: embedding server on {}",
        if gpu { "GPU (Vulkan)" } else { "CPU" }
    );

    let mut command = Command::new(&binary);
    command.arg("-m").arg(&model).args([
        "--host",
        "127.0.0.1",
        "--port",
        &port.to_string(),
        "--embeddings",
        "--pooling",
        "mean",
        "--ctx-size",
        "4096",
        "--batch-size",
        "4096",
        "--ubatch-size",
        "4096",
        "-ngl",
        if gpu { "all" } else { "0" },
        "--threads",
        "4",
        "--no-webui",
    ]);

    // Unsloth's projector is the compatible one. The current official
    // ggml-org "main" projector is a mislabeled qwen3vl_merger and must not
    // be used. Disable its unused audio encoder (~328 MB) before loading;
    // video has no separate encoder and uses the vision path.
    let mmproj = paths.embedder_mmproj();
    if mmproj.is_file() {
        match crate::mmproj::disable_audio(&mmproj) {
            Ok(true) => eprintln!("clipshot: disabled the unused audio encoder in the mmproj"),
            Ok(false) => {}
            Err(error) => eprintln!("clipshot: could not disable mmproj audio: {error}"),
        }
        command.arg("--mmproj").arg(&mmproj);
    }

    let child = spawn_with_log(&mut command, &log_path, &binary)?;
    await_health(
        child,
        port,
        300,
        "llama-server did not become healthy in 30 seconds",
        &log_path,
    )
    .await
}

pub(crate) fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);

    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let value = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((value >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((value >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((value >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(value & 0x3f) as usize] as char
        } else {
            '='
        });
    }

    out
}

/// A DRM render node means a usable hardware GPU backend is likely present.
/// Without one, keep all layers on the CPU so software Vulkan (llvmpipe) is not
/// mistaken for a GPU.
pub(crate) fn gpu_present() -> bool {
    std::fs::read_dir("/dev/dri")
        .map(|entries| {
            entries
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().starts_with("renderD"))
        })
        .unwrap_or(false)
}

pub(crate) fn free_port() -> Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    Ok(listener.local_addr()?.port())
}

fn normalize(vector: &mut [f32]) -> Result<()> {
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if !norm.is_finite() || norm <= f32::EPSILON {
        bail!("embedding vector has invalid norm");
    }
    for value in vector.iter_mut() {
        *value /= norm;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_and_normalizes() {
        let mut vector = vec![3.0f32; 300];
        vector.truncate(256);
        normalize(&mut vector).unwrap();
        let norm = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5);
    }

    #[test]
    fn base64_matches_known_value() {
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"M"), "TQ==");
    }

    #[test]
    fn prefixes_are_stable() {
        assert_eq!(document_input("x"), "title: none | text: x");
        assert_eq!(query_input("x"), "task: search result | query: x");
    }
}
