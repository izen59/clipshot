# Decisions

Short ADRs. If you change one, update this file and explain why.

## ADR-001 — Rust app + GNOME extension, not one or the other

**Context:** GNOME Wayland denies clipboard reads, global hotkeys, desktop overlays and paste
injection to normal clients. The shell cannot run SQLite/ONNX/llama efficiently.

**Decision:** One resident Rust process owns storage, search, OCR, embeddings and the GTK
window. A thin GJS extension owns clipboard access, hotkeys, panel, capture and paste. D-Bus
connects them.

**Consequences:** Two codebases and a D-Bus contract, but each half does what the platform
allows. The extension is not a second app: no storage, no models, no UI window.

## ADR-002 — `Meta.Selection` owner-changed; no polling

**Context:** The brief proposed 500 ms polling, which makes <100 ms ingest impossible. GNOME
Clipboard History and CopyQ both use `global.display.get_selection().connect('owner-changed')`.

**Decision:** Event-driven detection. The extension notifies the app; the app pulls. A pull
when the popup opens is the safety net for XWayland/same-source edges.

**Consequences:** Instant detection, no idle wakeups. `owner-changed` fires when the selection
source object changes; Wayland creates a new source per copy. If the same source updates in
place (rare, mostly XWayland), the popup-open refresh catches it.

## ADR-003 — Capture in the extension, portal only as fallback

**Context:** `org.gnome.Shell.Screenshot` D-Bus is allowlisted to the portal and media-keys
daemon; an extension's D-Bus call is denied. A normal client cannot draw a reliable global
overlay on GNOME Wayland. The portal's interactive screenshot writes a file into Pictures and
shows the full GNOME UI.

**Decision:** The extension draws a St selection overlay and calls the `Shell.Screenshot`
GObject in-process, returning PNG bytes. Modes: region, active window, full screen, active
monitor. Portal fallback for region/screen when the extension is absent.

**Consequences:** Exact ShareX/Snipping-Tool-style modes, no Pictures litter, no extra
permissions. Window/monitor capture cannot be reproduced by the portal and report an error
instead of capturing the wrong thing.

## ADR-004 — Plain `gtk4-rs` + libadwaita, one window

**Context:** The brief specified relm4 and separate popup/history windows. The product is one
searchable list; relm4's component layer adds concepts without a runtime benefit.

**Decision:** Plain `gtk4-rs` + libadwaita. One pre-created `ApplicationWindow` with compact
and expanded modes. `relm4` removed.

**Consequences:** Fewer dependencies and less UI code. Focus/paste remains a hard gate at M2;
if reliable focus cannot be achieved, the fallback is a shell-native quick picker (GCH style)
while the GTK window remains the manager.

## ADR-005 — PP-OCRv6 small det + small rec

**Context:** OCR must be fast on CPU and independent of the VLM. V5-mobile scored 86.0 printed
English / 57.6 screen; v6-small scores 93.3 / 79.7. Medium det costs 62 MB and +0.1 printed
English; medium rec costs 76 MB and is per-line.

**Decision:** Official PP-OCRv6 small det (9.9 MB) + small rec (21.2 MB) + v6 dict. Det long
side 800; rec height 48, aspect-preserving width clamped to [320, 3200]; 4 ORT threads.

**Consequences:** Measured ~0.47 s for a dense 16-line 800×600 region, ~0.27 s for a paragraph,
and ~0.56 s warm for a 1024×186 13 px paragraph. Squashing wide lines to 320 px fails; the
original 960 px cap also failed because it still compressed a 1000 px line 3-4x and dropped
whole characters (`remaining` → `remaing`). 3200 px is PP-OCRv6's documented dynamic maximum
and restores that fixture to 100% character accuracy. Medium/tiny tiers are a future config
choice, not v1.

## ADR-006 — Embeddings in v1, VLM deferred

**Context:** Embeddings power semantic search; the VLM only turns table images into markdown.
They are independent models. V1 should stay small.

**Decision:** Ship EmbeddingGemma-2 Q8 (310 MB) + llama-server in v1. Use the Vulkan build,
pass `-ngl all` when `/dev/dri/renderD*` exists and `-ngl 0` otherwise; the archive also contains
the CPU backend. Defer VisionPsy2 850M q5_k_m-imat + mmproj (692 MB) and the table action to S5.

**Image vectors:** use Unsloth's projector (`gemma4v`, projection_dim 512, SHA `90e7b0…`) with
the Unsloth text Q8. The current official `ggml-org` `main` projector is a mis-uploaded
`qwen3vl_merger` (1024, no audio) and is rejected. Verified red/blue image cosine 0.891,
cross-modal 0.605. On first start the app flips `clip.has_audio_encoder` to false: the audio
encoder is 327.6 MB of the 554.7 MB mmproj, is never used, and costs ~0.4 GB VRAM. Video has no
separate encoder (frames go through vision). If the projector is absent, `embed_image` falls
back to the screenshot's OCR text.

**Consequences:** v1 is complete for the brief's semantic search. The model footprint is
341 MB, not 1 GB. The VLM never touches the OCR path.

## ADR-007 — System ONNX Runtime via `load-dynamic`

**Context:** `ort`'s defaults download ORT 1.31 and the brief only requires ONNX Runtime. The
machine already has `libonnxruntime.so.1.23`.

**Decision:** `ort` with `default-features = false`, `features = ["std", "load-dynamic",
"api-23"]`, and `ORT_DYLIB_PATH` pointing at the installed 1.23 library. No
`libonnxruntime-dev` requirement, no build-time download.

**Consequences:** Smaller build, reproducible. If the runtime library is missing, OCR is
disabled fail-soft. V6 ONNX is opset 14/11, within 1.23.

## ADR-008 — Clipboard is pulled by the app, not pushed by the extension

**Context:** Pushing text/image blobs from GJS means the extension must know about ingestion,
and large images cross D-Bus whether needed or not.

**Decision:** The extension exposes `GetClipboardFormats` / `GetClipboardData(format) -> ay`;
the app asks only for what it wants. This follows CopyQ's GNOME extension design and supports
images as raw bytes without temp files.

**Consequences:** Cleaner separation, format-aware ingestion, less traffic. The extension
still checks `x-kde-passwordManagerHint` before exposing data.

## ADR-009 — zbus owns `org.clipshot.App`; GApplication is NON_UNIQUE

**Context:** A `GApplication` with the same application id owns the bus name, which conflicts
with zbus exporting `org.clipshot.App`.

**Decision:** Run `adw::Application` with `ApplicationFlags::NON_UNIQUE`; zbus owns the name
and exports `/org/clipshot/App`. Single-instance enforcement comes from name ownership. The
application is held (`hold()`) and starts hidden under systemd.

**Consequences:** `busctl` works as specified and a second instance exits. GApplication's
desktop activation is not used.

## ADR-010 — SQLite dedupe and retention

**Decision:** SHA-256 unique; duplicate copies bump `ts`/`source_app` and repair a stale `path`.
FTS5 external content with explicit triggers. `Forget` deletes the row, FTS entry, vector and
manager-owned image copy; it never deletes a `~/Pictures/clipshot` file. Image rows keep the
thumb, manager-owned full-resolution path and OCR text for search only; bytes are never in
SQLite. Text rows live forever. Unpinned image history is capped at 500 rows / 2 GiB and pruned
oldest-first; pinned rows are exempt.

**Consequences:** The manager owns a durable, self-contained image history: every copied image is
written byte-for-byte under `$XDG_DATA_HOME/clipshot/images` in its original format. Screenshots
are therefore stored twice, once in `~/Pictures/clipshot` and once in app data; this is
intentional. Deleting or moving either copy leaves the other untouched. The cap bounds growth
without losing pinned items.

## ADR-011 — Capture modes and coordinates

**Decision:** Region uses the St overlay's physical stage coordinates directly with
`screenshot_area` (no scaling conversion). Window uses `screenshot_window(include_frame=true,
include_cursor=false)` by default. Screen uses `screenshot(false)`. Monitor uses
`get_current_monitor`/`get_monitor_geometry` + `screenshot_area`.

**Consequences:** Matches ShareX/Snipping Tool's main modes without client-side windows.
HiDPI/multi-monitor must be verified on real hardware in S3.

## ADR-012 — Paste shortcut is still measured

**Context:** GCH uses Shift+Insert keycodes; Pano uses Ctrl+V keyvals; the brief says Ctrl+V.

**Decision:** Implement both, configurable in the extension schema (`paste-shortcut`). The
nested key-catcher test showed Shift+Insert works and Ctrl+V via keyvals did not; both now use
Linux keycodes, and **Shift+Insert is the default**. It works in terminals, GTK and Qt.

**Consequences:** Ctrl+V remains available in the schema, but Shift+Insert is the reliable
choice for the four-app M2 matrix.

## ADR-013 — Secrets filtering at two layers

**Decision:** The extension rejects any clipboard advertising `x-kde-passwordManagerHint` before
data crosses D-Bus. The app additionally filters source app (config), regex patterns, Luhn card
numbers and the 1 MB text cap. The exclusion list lives in
`${XDG_CONFIG_HOME}/clipshot/config.json`, not in code.

**Consequences:** Password-manager secrets are stopped as early as possible. Pattern misses are
still possible, so the product must never log contents. See `docs/SECURITY.md`.

## ADR-014 — License deliberately undecided

**Decision:** No license field or LICENSE file until the owner chooses. Agents must not add one.

## ADR-015 — Screenshot tool and clipboard manager are separate

**Context:** The initial implementation made screenshots insert their own history row. The owner
wants three distinct tools: screenshot, OCR, clipboard manager. History must be a consequence of
copying, not of the screenshot tool writing the database.

**Decision:** Screenshot actions (`Super+Shift+S`, `Shift+Print`, `Ctrl+Print`) only save a PNG
to `$XDG_PICTURES_DIR/clipshot` and copy image/png to the clipboard. The extension reports the
clipboard change and the clipboard manager ingests it like any other copied image: manager-owned
full-resolution copy, thumbnail, hidden OCR text, image vector, history row. OCR is a single
region action (`Super+Shift+T`) that copies text and creates a text-only item without saving an
image. Full-screen capture remains a D-Bus method but has no menu entry or hotkey.

**Consequences:** The screenshot tool cannot create history if the manager is paused, if the
clipboard copy fails, or if the extension is not loaded. The manager sees any application's
copied image, not just clipshot's. Screenshot files remain user-visible in Pictures; the manager
keeps an independent full-resolution copy so history survives moving or deleting them. The
database never holds image bytes. Screenshots have two search indexes — FTS over hidden OCR text and an
image vector — and `embed_image` falls back to the OCR-text vector if the projector is missing.
