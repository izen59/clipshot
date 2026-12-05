//! On-demand vision-language actions and optional search captions.
//!
//! The VLM is deliberately isolated: it runs its own `llama-server` child, and
//! nothing here touches OCR text, image embeddings or the existing FTS index.
//! Product code passes requests through `AppHandle`; captions live in their own
//! database tables and are fused into search as extra ranked lists.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use crate::infer::{base64, find_llama_server, free_port, gpu_present, ServerStatus};
use crate::paths::Paths;

pub const CAPTION_MODEL: &str = "VisionPsy2-850M-q5_k_m-imat";
pub const CAPTION_PROMPT_VERSION: i64 = 1;

const CAPTION_PROMPT: &str = "Write one short search phrase in English (max 15 words) describing what this image shows. Include visible text topics, content type (chart, table, code, UI, photo, diagram, receipt) and notable objects or numbers. Do not simply transcribe the visible text. Output only the phrase, without quotation marks or a 'Search for' prefix.";

/// The user-facing actions available on an image row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageAction {
    Markdown,
    Code,
    Latex,
    Json,
    Describe,
    ReadText,
}

impl ImageAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Markdown => "Markdown",
            Self::Code => "Code",
            Self::Latex => "LaTeX",
            Self::Json => "JSON",
            Self::Describe => "Describe",
            Self::ReadText => "Read text",
        }
    }

    pub fn prompt(self) -> &'static str {
        match self {
            Self::Markdown => "Convert the content of this image to GitHub-flavored Markdown. Preserve headings, lists, tables, links, and emphasis. If the image contains a table, use a Markdown table. Output only the Markdown, without a code fence or commentary.",
            Self::Code => "Transcribe the code in this image exactly. Preserve indentation, punctuation, and line breaks. Output only the code, without a code fence or commentary.",
            Self::Latex => "Transcribe the mathematical equations in this image as LaTeX. Use $...$ for inline math and $$...$$ for display math. Output only the LaTeX, without commentary.",
            Self::Json => "Extract the structured data in this image as one JSON object. Use descriptive keys and preserve numbers, dates, and identifiers exactly. Output only the JSON, without a code fence or commentary.",
            Self::Describe => "Describe this image in one sentence of at most 30 words. State the content type, main subject, and visible text topics. Do not guess. Output only the sentence.",
            Self::ReadText => "Transcribe all visible text in this image exactly, preserving reading order and line breaks. Output only the text.",
        }
    }

    pub fn max_tokens(self) -> u32 {
        match self {
            Self::Latex | Self::Describe => 160,
            _ => 1024,
        }
    }
}

#[derive(Debug, Clone)]
pub struct VlmStatus {
    pub binary: Option<PathBuf>,
    pub model: PathBuf,
    pub mmproj: PathBuf,
    pub ready: bool,
}

pub fn status(paths: &Paths) -> VlmStatus {
    let binary = find_llama_server(paths);
    let model = paths.vlm();
    let mmproj = paths.vlm_mmproj();
    let ready = binary.is_some() && model.is_file() && mmproj.is_file();
    VlmStatus {
        binary,
        model,
        mmproj,
        ready,
    }
}

pub fn mime_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        _ => "image/png",
    }
}

pub struct Vlm {
    paths: Paths,
    client: reqwest::Client,
    server: Mutex<Option<Server>>,
    request: Mutex<()>,
    idle_minutes: AtomicU64,
    last_activity: StdMutex<Instant>,
    active_requests: AtomicUsize,
}

struct Server {
    child: Child,
    port: u16,
}

/// Keeps an in-flight request visible to the idle monitor and refreshes the
/// activity timestamp when it finishes.
struct ActiveRequest<'a> {
    vlm: &'a Vlm,
}

impl Drop for ActiveRequest<'_> {
    fn drop(&mut self) {
        self.vlm.active_requests.fetch_sub(1, Ordering::SeqCst);
        self.vlm.touch();
    }
}

impl Vlm {
    pub fn new(paths: Paths) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(180))
            .build()
            .unwrap_or_default();
        Self {
            paths,
            client,
            server: Mutex::new(None),
            request: Mutex::new(()),
            idle_minutes: AtomicU64::new(3),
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

    /// Stop the child if it has been idle long enough and no request is running.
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

        let mut guard = self.server.lock().await;
        if self.active_requests.load(Ordering::SeqCst) > 0 {
            return false;
        }
        let Some(mut server) = guard.take() else {
            return false;
        };
        let _ = server.child.start_kill();
        let _ = server.child.wait().await;
        eprintln!("clipshot: VLM server slept after {minutes} idle minute(s)");
        true
    }

    pub async fn run(&self, action: ImageAction, bytes: &[u8], mime: &str) -> Result<String> {
        let raw = self
            .complete(action.prompt(), action.max_tokens(), bytes, mime)
            .await?;
        let text = clean_output(&raw);
        if text.is_empty() {
            bail!("VLM returned no usable text");
        }
        Ok(text)
    }

    pub async fn caption(&self, bytes: &[u8], mime: &str) -> Result<String> {
        let raw = self.complete(CAPTION_PROMPT, 96, bytes, mime).await?;
        clean_caption(&raw).context("VLM returned no usable caption")
    }

    async fn complete(
        &self,
        prompt: &str,
        max_tokens: u32,
        bytes: &[u8],
        mime: &str,
    ) -> Result<String> {
        // llama-server handles one generation at a time; serialising here also
        // makes the idle guard simple and keeps action latency predictable.
        let _request = self.request.lock().await;
        self.active_requests.fetch_add(1, Ordering::SeqCst);
        self.touch();
        let _active = ActiveRequest { vlm: self };

        let port = self.ensure_server().await?;
        let encoded = base64(bytes);
        let body = serde_json::json!({
            "model": "clipshot-vlm",
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": prompt},
                    {"type": "image_url", "image_url": {
                        "url": format!("data:{mime};base64,{encoded}")
                    }}
                ]
            }],
            "temperature": 0,
            "max_tokens": max_tokens,
            "stream": false
        });

        let response = self
            .client
            .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
            .json(&body)
            .send()
            .await
            .context("calling llama-server /v1/chat/completions")?;

        if !response.status().is_success() {
            // Never include the response body: llama-server can echo request
            // content in validation errors, which may be clipboard text.
            bail!("VLM request failed ({})", response.status());
        }

        let body: serde_json::Value = response.json().await?;
        let choice = &body["choices"][0];
        let content = choice["message"]["content"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_owned();
        if content.is_empty() {
            let reason = choice["finish_reason"].as_str().unwrap_or("unknown");
            bail!("VLM returned empty content (finish_reason={reason})");
        }
        Ok(content)
    }

    async fn ensure_server(&self) -> Result<u16> {
        let mut guard = self.server.lock().await;

        if let Some(server) = guard.as_mut() {
            if server.child.try_wait()?.is_none() {
                return Ok(server.port);
            }
            // The child died; drop it and start a fresh one below.
            *guard = None;
        }

        let server = Server::start(&self.paths).await?;
        let port = server.port;
        *guard = Some(server);
        Ok(port)
    }

    /// Snapshot of the child process without starting it.
    pub async fn server_status(&self) -> ServerStatus {
        let mut guard = self.server.lock().await;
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
                Err(error) => eprintln!("clipshot: VLM server status failed: {error}"),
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

    pub async fn health(&self) -> Result<ServerStatus> {
        let mut status = self.server_status().await;
        let Some(port) = status.port else {
            return Ok(status);
        };

        let url = format!("http://127.0.0.1:{port}/health");
        match tokio::time::timeout(Duration::from_secs(2), self.client.get(&url).send()).await {
            Ok(Ok(response)) => status.healthy = Some(response.status().is_success()),
            Ok(Err(error)) => {
                eprintln!("clipshot: VLM health request failed: {error}");
                status.healthy = Some(false);
            }
            Err(_) => {
                eprintln!("clipshot: VLM health check timed out");
                status.healthy = Some(false);
            }
        }
        Ok(status)
    }

    /// Stop and start a fresh child. Doubles as "start" when stopped.
    pub async fn restart(&self) -> Result<ServerStatus> {
        let mut guard = self.server.lock().await;
        if let Some(mut server) = guard.take() {
            let _ = server.child.start_kill();
            let _ = server.child.wait().await;
        }

        let server = Server::start(&self.paths).await?;
        let status = ServerStatus {
            running: true,
            pid: server.child.id(),
            port: Some(server.port),
            healthy: Some(true),
            gpu: gpu_present(),
        };
        *guard = Some(server);
        self.touch();
        Ok(status)
    }

    /// Stop the child to release RAM/VRAM. The next request starts a new one.
    pub async fn stop(&self) -> bool {
        let mut guard = self.server.lock().await;
        let Some(mut server) = guard.take() else {
            return false;
        };
        let _ = server.child.start_kill();
        let _ = server.child.wait().await;
        true
    }
}

impl Server {
    async fn start(paths: &Paths) -> Result<Self> {
        let binary = find_llama_server(paths)
            .context("llama-server not found; run scripts/fetch-llama.sh")?;
        let model = paths.vlm();
        let mmproj = paths.vlm_mmproj();
        if !model.is_file() {
            bail!(
                "VLM model missing: {} (run scripts/fetch-models.sh --vlm)",
                model.display()
            );
        }
        if !mmproj.is_file() {
            bail!(
                "VLM projector missing: {} (run scripts/fetch-models.sh --vlm)",
                mmproj.display()
            );
        }

        std::fs::create_dir_all(&paths.data_dir)?;
        let port = free_port()?;
        let log_path = paths.data_dir.join("llama-vlm.log");
        let log = std::fs::File::create(&log_path).context("creating llama-server VLM log")?;
        let log_err = log.try_clone()?;

        let gpu = gpu_present();
        eprintln!(
            "clipshot: VLM server on {} (log: {})",
            if gpu { "GPU (Vulkan)" } else { "CPU" },
            log_path.display()
        );

        let mut command = Command::new(&binary);
        command
            .arg("-m")
            .arg(&model)
            .arg("--mmproj")
            .arg(&mmproj)
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--ctx-size",
                "16384",
                "--batch-size",
                "2048",
                "--ubatch-size",
                "2048",
                "-ngl",
                if gpu { "all" } else { "0" },
                "--threads",
                "4",
                "--no-webui",
                "--jinja",
                "--chat-template-kwargs",
                r#"{"enable_thinking":false}"#,
                "--image-min-tokens",
                "64",
                "--image-max-tokens",
                "8192",
            ]);

        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err))
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("spawning {}", binary.display()))?;

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()?;
        let health = format!("http://127.0.0.1:{port}/health");

        for _ in 0..1200 {
            if let Some(status) = child.try_wait()? {
                bail!(
                    "VLM server exited during startup ({status}); see {}",
                    log_path.display()
                );
            }
            if let Ok(response) = client.get(&health).send().await {
                if response.status().is_success() {
                    return Ok(Self { child, port });
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let _ = child.start_kill();
        bail!(
            "VLM server did not become healthy in 120 seconds; see {}",
            log_path.display()
        );
    }
}

/// Remove one wrapping Markdown fence and a short "Here is ...:" preamble that
/// small models often add despite the prompt asking for output only.
pub fn clean_output(raw: &str) -> String {
    let text = raw.trim().trim_start_matches('\u{feff}').trim();
    if text.is_empty() {
        return String::new();
    }

    let first = text.lines().next().unwrap_or("").trim();
    if first.starts_with("```") {
        return strip_fence(text).unwrap_or(text).to_owned();
    }

    if let Some(position) = text.find("```") {
        let preamble = text[..position].trim();
        if preamble.len() <= 80
            && (preamble.ends_with(':') || preamble.ends_with('.') || preamble.ends_with('!'))
        {
            if let Some(body) = strip_fence(&text[position..]) {
                return body.to_owned();
            }
        }
    }

    text.to_owned()
}

fn strip_fence(text: &str) -> Option<&str> {
    let rest = text.trim_start().strip_prefix("```")?;
    let body = rest.split_once('\n')?.1;
    let end = body.rfind("```")?;
    Some(body[..end].trim())
}

/// Captions become FTS/vector input, so keep them short and reject refusals or
/// prompt echoes instead of indexing noise.
pub fn clean_caption(raw: &str) -> Option<String> {
    let cleaned = clean_output(raw);
    let line = cleaned
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;

    let line = line.trim_matches('"').trim_matches('\'').trim();
    let line = line
        .strip_prefix("Phrase:")
        .or_else(|| line.strip_prefix("phrase:"))
        .unwrap_or(line)
        .trim();
    let line = line
        .strip_prefix("Description:")
        .or_else(|| line.strip_prefix("description:"))
        .unwrap_or(line)
        .trim();

    // Small models sometimes answer with "Search for "..." instead of a bare
    // phrase. Clean that rather than throwing away an otherwise useful caption.
    let lower = line.to_ascii_lowercase();
    let line = if lower.starts_with("search for") {
        line["search for".len()..]
            .trim_start_matches([':', ' ', '"'])
            .trim()
    } else {
        line
    };
    let line = line.replace(['"', '`'], "");
    let line = line.trim();

    let lower = line.to_ascii_lowercase();
    for refusal in [
        "i'm sorry",
        "i am sorry",
        "i cannot",
        "i can't",
        "unable to",
        "no image",
        "as an ai",
    ] {
        if lower.starts_with(refusal) {
            return None;
        }
    }

    if line.len() < 10 {
        return None;
    }
    Some(truncate_at_word(line, 200))
}

fn truncate_at_word(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out = String::new();
    for (count, word) in text.split_whitespace().enumerate() {
        let next = if count == 0 {
            word.chars().count()
        } else {
            out.chars().count() + 1 + word.chars().count()
        };
        if next > max_chars {
            break;
        }
        if count > 0 {
            out.push(' ');
        }
        out.push_str(word);
    }
    if out.is_empty() {
        text.chars().take(max_chars).collect()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwraps_a_single_fence() {
        assert_eq!(clean_output("```python\nprint(1)\n```"), "print(1)");
    }

    #[test]
    fn drops_a_short_preamble_before_a_fence() {
        assert_eq!(
            clean_output("Here is the code:\n```python\nprint(1)\n```"),
            "print(1)"
        );
    }

    #[test]
    fn keeps_plain_markdown_with_an_inner_code_block() {
        let text = "# Notes\n\n```sh\nls\n```\n\nDone.";
        assert_eq!(clean_output(text), text);
    }

    #[test]
    fn accepts_a_normal_caption() {
        assert_eq!(
            clean_caption("\"Line chart of GPU usage with a spike at 14:00\""),
            Some("Line chart of GPU usage with a spike at 14:00".into())
        );
        assert_eq!(
            clean_caption("Phrase: GNOME Bluetooth settings panel"),
            Some("GNOME Bluetooth settings panel".into())
        );
    }

    #[test]
    fn rejects_refusals_and_short_captions() {
        assert_eq!(clean_caption("I'm sorry, I cannot see the image."), None);
        assert_eq!(clean_caption("An image."), None);
    }

    #[test]
    fn cleans_search_for_and_quotes_instead_of_dropping_the_caption() {
        assert_eq!(
            clean_caption("Search for \"clipboard items\""),
            Some("clipboard items".into())
        );
        assert_eq!(
            clean_caption("a caption with a \"quote\""),
            Some("a caption with a quote".into())
        );
    }

    #[test]
    fn truncates_a_long_caption_at_a_word_boundary() {
        let caption = "word ".repeat(80);
        let cleaned = clean_caption(caption.trim()).unwrap();
        assert!(cleaned.chars().count() <= 200);
        assert!(!cleaned.ends_with(' '));
    }

    #[test]
    fn maps_common_image_extensions() {
        assert_eq!(mime_for_path(Path::new("a.JPG")), "image/jpeg");
        assert_eq!(mime_for_path(Path::new("a.webp")), "image/webp");
        assert_eq!(mime_for_path(Path::new("a.png")), "image/png");
    }
}
