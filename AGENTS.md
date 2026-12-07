# AGENTS.md

Operational contract for anyone (human or agent) changing clipshot.

## Read this first, in order

1. `README.md` — what the product is and how to run it.
2. `docs/ARCHITECTURE.md` — process split, D-Bus contracts, data flow.
3. `docs/PLATFORM.md` — verified GNOME 50/Wayland facts and traps.
4. `docs/DECISIONS.md` — why the design is what it is; do not re-litigate silently.
5. `docs/VERIFY.md` — how to prove a stage works.
6. `docs/SECURITY.md` — what must not be stored or written to logs.

## Non-negotiables

- **GNOME Wayland only.** No X11 fallback, `xdotool`, `grim`, `slurp`, `scrot`, or
  StatusNotifierItem/AppIndicator.
- **One resident Rust process.** The GTK UI lives in that process. The GNOME extension runs
  inside gnome-shell; it must not become a second app with storage or models.
- **The extension is the only clipboard/hotkey/capture/paste authority.** Do not try to read
  the clipboard from Rust while another app is focused.
- **No polling for clipboard changes.** Use `Meta.Selection` `owner-changed`.
- **Three separate tools, one process.** Screenshot actions only save a PNG to
  `$XDG_PICTURES_DIR/clipshot` and copy it to the clipboard. They must not insert history rows,
  OCR, or embed. The clipboard manager observes every clipboard change and owns history: it
  ingests text and supported raster images (PNG/JPEG/WebP/BMP), OCRs images for search and
  copying, and embeds them. Image OCR may be shown in manager rows and More Info; do not write
  it to logs, and keep the outward `Search` D-Bus method returning `[image]`. The database never
  holds full image bytes: only a thumbnail, the managed path, OCR text and a vector. OCR actions
  save no image.
- **Images are manager-owned.** A copied image gets an independent, byte-for-byte copy at
  `$XDG_DATA_HOME/clipshot/images/<sha256>.<ext>` (`0600`), preserving its original format and
  extension. Never hardlink it to `~/Pictures/clipshot`; duplicate storage is intentional so the
  manager is self-contained. Unpinned image history is capped at 500 rows / 2 GiB and pruned
  oldest-first. `Forget` deletes the manager copy only, never the user's Pictures file.
- **Never log clipboard or OCR contents.** Log IDs, counts, paths, reasons, timings only.
- **Do not add dependencies without asking.** Current approved additions: `regex`.
  `relm4` was intentionally removed in favour of plain `gtk4-rs`.
- **Do not add models or binaries to git.** Everything under `models/` except its README, and
  any `.onnx`/`.gguf` file, is ignored.
- **Do not add a license** until the owner chooses one.
- **Do not change anything outside this repo** (system packages, GNOME settings, user units)
  without explicit approval. `scripts/install.sh` is the sanctioned installer.

## Environment assumptions (verified)

- Ubuntu 26.04.1, GNOME Shell 50.1, Wayland, Rust 1.100.
- GTK 4.22 / libadwaita 1.9 available; dev packages must be installed to build the GUI.
- `libonnxruntime.so.1.23` is installed; `ort` uses `load-dynamic` + `api-23`.
- llama.cpp b12994 **Vulkan** prebuilt supports `gemma-embedding2` and `qwen35/qwen3vl`.
  `-ngl all` is passed when `/dev/dri/renderD*` exists, otherwise `-ngl 0` (CPU); the Vulkan
  archive still contains the CPU backend.
- Shell screenshot D-Bus is access-denied to normal clients; see `docs/PLATFORM.md`.

## Repo map

```
src/lib.rs        core library (no GTK, testable without dev packages)
src/main.rs       binary: CLI (`--hidden`, `--show`, `--doctor`, `--backfill`), zbus setup
src/ui.rs         the single GTK window, filters, previews, settings and embedding status
src/dbus.rs       org.clipshot.App interface + UiCommand
src/db.rs         SQLite, schema, FTS triggers, dedupe, vectors
src/search.rs     FTS query sanitising + reciprocal-rank fusion
src/secrets.rs    configurable filters + exclusion list + regex/Luhn checks
src/settings.rs   database/server status snapshots + health report
src/paths.rs      XDG/model/llama path resolution
src/ocr.rs        PP-OCRv6 det+rec, box extraction, CTC decode, width policy
src/infer.rs      llama-server supervision, GPU/CPU offload, text/image embeddings
src/vlm.rs        optional VLM runtime: separate llama-server, image actions and captions
src/image_edit.rs pure preview crop geometry, PNG encoding and save helpers
src/mmproj.rs     one-time GGUF metadata patch: disable the unused audio encoder
src/capture.rs    CaptureMode and extension capture proxy
examples/ocr_probe.rs    dev-only OCR timing/accuracy probe
examples/embed_probe.rs  dev-only llama-server/vector probe
examples/vlm_probe.rs    dev-only VLM action/caption quality and latency probe
extension/        GJS shell extension: hotkeys, selector, clipboard, capture, feedback
extension/schemas/org.clipshot.keys.gschema.xml   keybindings + paste mode
scripts/          fetch-models, fetch-llama, install, dev-nested, dev-nested-paste
packaging/        clipshot.service, org.clipshot.App.desktop.in
assets/           installed icon variants; see assets/README.md
docs/             architecture, decisions, platform, verify, security
```

## Build and test

Core checks (no GTK required):

```bash
cargo fmt --all -- --check
cargo check --lib --no-default-features
cargo test  --lib --no-default-features
cargo clippy --lib --no-default-features -- -D warnings
```

VLM probe (dev-only, requires `./scripts/fetch-models.sh --vlm`):

```bash
cargo run --no-default-features --example vlm_probe -- --dir DIR
```

GUI checks (GTK/libadwaita dev packages required):

```bash
cargo build --release --features gui
cargo clippy --all-targets --features gui -- -D warnings
```

Always run the core tests after changing `db.rs`, `search.rs`, `secrets.rs`, `paths.rs` or
`dbus.rs`. Always run the GUI build after changing `main.rs` or `ui.rs`.

For extension changes, prefer the nested harness instead of logging out:

```bash
cargo build --release --features gui
./scripts/dev-nested.sh
./scripts/dev-nested-paste.sh
```

It uses a private D-Bus/Wayland session, temporary app data, and the real models. Ubuntu
26.04 lacks `/usr/libexec/mutter-devkit`, so the guide's visible `--devkit` shell cannot start;
the harness uses `--headless --virtual-monitor` and automates screen/window capture, clipboard
image ingestion, the feedback preview, OCR, embeddings and search. One logout/login is still
required for the real session to load changed extension code.

## Stage status

| Stage | Scope | Status |
|---|---|---|
| S0 | scaffold, D-Bus skeleton, extension panel/hotkeys, doctor | complete |
| S1 | text clipboard ingestion, dedupe, pause, secret tests | complete (verified) |
| S2 | one-window UI, hybrid search, paste, pin/forget, thumbnails/preview | implemented; search, filters, row actions, in-window previews and pause banner complete; Shift+Insert nested check passes; formal four-app matrix not recorded |
| S3 | screenshot/OCR tools, clipboard image ingestion, managed image store, PP-OCRv6 | implemented; nested harness passes; real-session region/OCR/retry confirmed |
| S4 | EmbeddingGemma-2 text + image vectors, Vulkan llama-server, RRF, backfill, audio patch | implemented; GPU path and image search used in the real session |
| S5 | VLM image actions and caption search | implemented; nested action menu, preview, caption worker and caption-only search pass; real-session checks pending |
| S6 | interactive image preview: zoom/pan, copy, crop, Save As | implemented; nested zoom/pan/crop/copy/save and VLM-back checks pass |
| H1 | hardening sweep: ingest serialization, atomic images, caption cursors/epoch, debounced search, shared server lifecycle | 1.6.2; core tests, clippy, release build and nested harness pass |
| H2 | private-filter Settings, excluded-app editor, OCR row/More Info visibility | 1.7.1; core tests, clippy and nested settings/OCR probes pass |
| H3 | OCR completion confirmation sound | 1.7.2; core tests, clippy and GUI build pass; real-session sound check pending |
| H4 | all capture modes and the manager keep open panel menus | 1.7.4; nested selector, monitor, menu-state, captured-text and manager-focus probes pass |
| H5 | stable Ctrl/Shift selection for older manager rows | 1.7.5; nested ctrl-click and shift-range probes pass |
| v1 | multi-select/batch actions, panel lifecycle, settings/maintenance, sweep | code complete; four-app paste matrix pending |

Current functionality also includes standalone manager copies of images, screenshot sound +
preview, an OCR completion sound, capture and manager actions that leave open panel menus alone,
right-click retry in the region selector, a capped image history (500 / 2 GiB), the manager window
with debounced hybrid search, cached thumbnails, All/Text/Images/Pinned filters, row actions,
Ctrl/Shift multi-select with a batch bar and context menu, in-window text/image previews with
zoom, pan, copy-image, crop and Save As, a pause banner, a Settings page with database
health/maintenance, embedding-server controls, a hotkey editor and optional image understanding
(VLM actions plus opt-in search descriptions), explicit **Copy text (OCR)**, empty states,
per-item embedding/described status and a database-backed **More Info** page, plus the
app/dock/panel icons and the `clipshot --show` desktop entry.

Definition of done for every stage:

1. `cargo fmt --all -- --check` clean.
2. `cargo test --lib --no-default-features` passing.
3. GUI build and clippy clean once GTK is installed.
4. Manual checks in `docs/VERIFY.md` for that stage pass on the real GNOME session.
5. `README.md`/docs updated if behaviour or commands changed.
6. One commit per stage, not per file.

## D-Bus contracts

App: `org.clipshot.App` at `/org/clipshot/App`.

Implemented: `Capture`/`CaptureWindow`/`CaptureScreen`/`CaptureMonitor` (screenshots),
`OcrRegion` (OCR only),
`ShowHistory`, `ShowHistoryFor`, `Search`, `Pause`, `Resume`, `Pinned`, `Forget`, `Quit`,
`NotifyClipboardChanged`, property `Paused`. Search returns `a(ssd)` (id, display text, score);
image rows return `[image]`, never OCR text. Use `Item::display_text()` for outward text and
`Item::row_text()` for manager rows; never send `Item.text` directly for image rows.

Extension service: `org.clipshot.Shell` at `/org/clipshot/Shell` with
`CaptureRegion/CaptureWindow/CaptureScreen/CaptureMonitor -> ay`, `GetClipboardFormats -> as`,
`GetClipboardData(format) -> ay`, `SetClipboardText(text)`, `SetClipboardImage(image: ay)`,
`SetClipboardImageMime(image: ay, mime: s)`, `ScreenshotFeedback(png: ay)`, `OcrFeedback()`,
`Paste(text)`, `GetHotkeys -> a(sas)`, `SetHotkey(name, as)`, `ResetHotkey(name)` and
`PauseHotkeys(b)`.

Clipboard is **pull**, not push: extension emits/notifies, app asks for formats/data.
Never move large images through JSON; D-Bus `ay` is fine.

The extension adds the panel button and its hotkeys only while `org.clipshot.App` is owned
(`Gio.bus_watch_name`). Quit or a crash removes them; starting the app re-adds them.

## Coding rules

- Keep the core (`src/lib.rs` and modules) free of GTK imports; only `main.rs`/`ui.rs` may use
  `gtk`/`adw`. This keeps `cargo test --lib --no-default-features` useful.
- No `unwrap()`/`expect()` in production paths except documented invariants. Tests may use them.
- DB writes that span rows (Forget) must be transactional; FTS and vector rows must not leak.
- All SQL uses parameters. FTS input goes through `search::fts_query`.
- Convert timestamps to ms since epoch; store vectors as little-endian `f32` BLOBs.
- Keep the window pre-created and hidden; `ShowHistory` presents it. Do not spawn a process
  to show a window.
- No clipboard content in `eprintln!`/journal. No model file contents in logs.
- Prefer small modules and plain functions over frameworks. The UI is one window by design.

## Known traps

- Shell screenshot D-Bus (`org.gnome.Shell.Screenshot`) is allowlisted to the portal and
  media-keys daemon. Normal clients and extensions are denied. Use the in-process
  `Shell.Screenshot` GObject from the extension. The portal fallback is design notes only and
  is **not implemented**; without the extension, capture fails with an error.
- `Meta.Selection` is reachable via `global.display.get_selection()` in an extension. Use
  `owner-changed`; `Meta.SelectionType` names are `SELECTION_CLIPBOARD`/`SELECTION_PRIMARY`.
- `SelectArea` output and `screenshot_area` input are physical stage coordinates; do not
  apply the scale factor twice.
- If a portal fallback is added later, GNOME >= 46 rejects an empty parent window on the
  Screenshot portal; pass `wayland:`.
- GNOME Wayland clipboard copies require a visible window when the app owns the clipboard;
  the extension's `St.Clipboard`/Meta source path avoids that. Paste injection uses
  `Clutter.VirtualInputDevice` with microsecond timestamps.
- A newly installed extension is loaded only at session start on Wayland; one logout/login.
  For iteration, use `scripts/dev-nested.sh` (private D-Bus + headless virtual monitor).
  `mutter-devkit` is not packaged on Ubuntu 26.04, so `gnome-shell --devkit --wayland` fails
  with `Failed to launch devkit`; the headless harness is the supported dev loop here.
- `ort` defaults to downloading ORT 1.31; this repo pins `default-features = false`,
  `load-dynamic`, `api-23` to use the installed 1.23.
- Do not switch `scripts/fetch-llama.sh` back to `llama-...-ubuntu-x64.tar.gz`; that archive is
  CPU-only. The pinned Vulkan archive (`147b0ea4…`) includes the CPU backend, so it is safe on
  machines without a GPU.
- The app flips `clip.has_audio_encoder` to false in the mmproj once (`src/mmproj.rs`). Do not
  remove this: the unused audio encoder costs ~328 MB of weights / ~0.4 GB VRAM. The patched
  file hash is `6fa5d091…`; `fetch-models.sh` accepts both the Unsloth original and that
  patched hash. Video has no separate encoder, so there is nothing to disable for video.
- The owner approved clearing GNOME's `show-screenshot-ui` (`Print`), `screenshot`
  (`Shift+Print`) and `screenshot-window` (`Alt+Print`) bindings so clipshot can use them. If a
  GNOME update restores them, re-run the `gsettings` commands in `docs/PLATFORM.md`.
- SIGTERM does not run Rust destructors, so a llama-server child can be orphaned. Graceful
  `Quit` and `--backfill` stop the child explicitly; the nested harness reaps it with `pkill -P`.
  Check `pgrep -af llama-server` after killing the app manually.
- The extension must not suppress `owner-changed` for `SetClipboardImage`; the clipboard
  manager needs that notification to ingest the screenshot. `SetClipboardText`/`Paste` keep
  their self-write suppression.
- The OCR confirmation sound is a separate `OcrFeedback()` call made only after successful OCR,
  storage and `SetClipboardText`. Do not move it into `OcrRegion` or the selector's close handler:
  cancelled selections and empty OCR results must stay silent.
- Use the **Unsloth** `mmproj-Q8_0.gguf` (`gemma4v`, projection_dim 512) with the Unsloth text
  Q8. The current official `ggml-org/embeddinggemma-2-GGUF` `main` projector is a mis-uploaded
  `qwen3vl_merger` (projection_dim 1024, no audio) and is rejected by llama.cpp. The old official
  revision `bfcd298762` also works, but do not switch to the official `main`. If the projector
  is missing, `embed_image` falls back to the image's stored OCR text.
- Never reuse `MMPROJ_URL`/`MMPROJ_SHA` for the VLM. The embedding projector and
  `VLM_MMPROJ_URL`/`VLM_MMPROJ_SHA` are different files; `scripts/fetch-models.sh --vlm` must not
  write the VisionPsy2 projector into `embed/`.
- OCR rec width matters: keep the aspect-preserving width clamp at [320, 3200] (see
  `src/ocr.rs`). At 960 px a 1000 px-wide 13 px line is compressed 3-4x and drops whole
  characters; 3200 px is PP-OCRv6's deployment maximum and restores small UI text.
- EmbeddingGemma-2 requires task prefixes and L2 renormalisation after 256-d truncation.
- FTS5 external-content tables need the insert/delete/update triggers in `db.rs`; do not
  insert into `items_fts` manually alongside them.
- Secret filtering has independent flags for excluded apps, API keys, PEM blocks, JWTs, password
  assignments and card numbers (`config.json` + Settings → Privacy and filtering). `AppHandle`
  swaps a rebuilt `SecretFilter` under a mutex; a poisoned lock must fail closed. Built-in
  patterns live in `secrets.rs`, legacy copies in `patterns` are stripped on load, and remaining
  custom patterns always apply. Do not make every filter unconditional again.
- Clipboard pulls must stay serialized by `AppHandle::ingest_lock`; otherwise two fast copies can
  interleave OCR/DB work or commit out of order. Managed images are decoded before writing and
  installed with temp file + fsync + rename. Orphan cleanup only deletes `<64 hex>.<ext>` files,
  so a user-saved file in the images directory is left alone.
- Reindex, backfill, the caption worker and the Settings caption batch must use the id-cursor
  queries (`*_after`). Re-querying the oldest batch and filtering failures in memory starves newer
  rows behind a full batch of failures.
- `GApplication` parses process arguments. Parse clipshot's own flags first and pass only the
  program name to `run_with_args(&["clipshot"])`; otherwise `--hidden` aborts startup with
  `Unknown option --hidden`.
- The GTK app ID, window icon name, desktop file name and Wayland WM class are all
  `org.clipshot.App`. If the dash icon or association breaks, check
  `~/.local/share/applications/org.clipshot.App.desktop` (`Icon=org.clipshot.App`) and the
  installed hicolor icons. `clipshot --show` activates the resident app; do not rename one of
  these identities without updating the others.
- Do not install a full-color scalable `org.clipshot.App.svg`. GNOME prefers it at app-grid
  sizes; the old one produced a small clipboard inside a dark tile. The full-color icon is
  raster-only (256/512 PNGs) and the scalable icon is the symbolic panel glyph.
- The panel button must fill the panel height (`y_align FILL`, `y_expand`) and keep the standard
  pill width (`-natural-hpadding: 10px`) and 1.2em glyph; otherwise its hover pill is much
  smaller than the other indicators. The glyph is `org.clipshot.App-symbolic`; changing its
  size/padding or the button class requires a logout/login to reload
  `extension.js`/`stylesheet.css`.
- Do not add the panel button unconditionally in `enable()`. It follows `org.clipshot.App`
  through `Gio.bus_watch_name`, so Quit/crash removes it and starting the app restores it.
  Keep the indicator's `destroy` handler in sync: the panel can dispose actors before the bus
  watch fires during logout, and touching a disposed actor logs a `Gjs-CRITICAL`.
- `ClipboardService` must cancel an open `AreaSelector` when the app name vanishes or the
  extension disables; otherwise a crash during region selection leaves a full-screen modal grab.
  The paste focus guard must compare `org.clipshot.app`, not `clipshot`, because that is the
  Wayland WM class.
- `GtkListBox` with `activate-on-single-click` enabled activates on Ctrl/Shift+click and skips
  its multiple-selection path. The manager's capture-phase click controller flips the property
  per press; do not remove it. Never call `list.grab_focus()` in that press handler: it scrolls
  the list back to row 1 before GTK processes the click. GTK also does not update its internal
  Shift anchor on Ctrl+click, so the app tracks `selection_anchor` (item id) and applies
  Shift ranges itself. Batch Forget must use `Db::forget_many` in one transaction, never a loop
  of single deletes, and batch Copy must include text rows only (never image OCR).
- Settings maintenance must stay off the GTK thread: use `spawn_blocking` for SQLite checks and
  VACUUM, and the Tokio runtime for reindex/server actions. Reindex targets rows without a valid
  vector (missing or wrong length), embeds the managed image first and falls back to OCR text,
  and must not retry the same failed row forever in one run.
- The embedding child auto-sleeps after `config.llama_idle_minutes` (default 10, `0` disables).
  `AppHandle::start_idle_monitor` checks every 30 seconds; `Infer` must keep the active-request
  guard and touch activity on every embedding request so a long request cannot be stopped
  mid-flight. The Settings page writes this value back to `config.json` atomically (`0600`).
- Both `llama-server` children use the shared `ManagedServer`/`await_health`/`spawn_with_log`
  helpers in `infer.rs`. Keep idle stops guarded by `active_requests`; do not fork the lifecycle
  code back into `vlm.rs`.
- Self-write detection stores only a SHA-256 in `last_written`, never the copied text. Do not put
  clipboard contents back into that slot; it would retain secrets in memory after a suppressed
  event.
- The manager debounces the semantic query by 140 ms and caches thumbnail textures by item id and
  content fingerprint. Do not call `Infer::embed_query` directly from `search_changed` or decode a
  thumbnail on every refresh.
- The VLM is optional and additive. `src/vlm.rs` runs a second `llama-server` child with
  `qwen35`; pass `--jinja`, `--chat-template-kwargs '{"enable_thinking":false}'`, the image
  token limits, and `-ngl all` when a DRM render node exists. It must never replace OCR text,
  item vectors or the item FTS triggers. Image actions are preview-first and do not create
  history rows. Captions use separate `captions`/`captions_fts`/`caption_vectors` tables and
  join search as weighted (0.5) RRF lists; disabling or clearing them must restore the original
  two-list fusion exactly.
- Caption generation runs in a background worker and an optional one-shot Settings batch. Both
  walk images with `images_missing_caption_after` and an increasing id cursor; a failed row must
  only be skipped, never retried forever or allowed to hide newer rows. Both use `caption_one`;
  the batch sets `captioning` so the worker pauses. `vlm_captions` defaults to false; sparse mode
  only describes images whose OCR text is missing or under 80 characters. The VLM idle timeout is
  `vlm_idle_minutes` (default 3), independent of the embedding child. Clearing descriptions bumps
  `caption_epoch`, turns the feature off, and `caption_one` takes `caption_task_lock`, re-checks
  `caption_is_current`, and checks the epoch before storing and after the caption embedding;
  caption vectors are only inserted while the caption row still has the same text.
- `Db::item_details` feeds **More Info**. It shows the generated caption and the full OCR text
  for images (both selectable/copyable), plus SHA-256, path, file size, image dimensions, vector
  dimensions and caption model/version. `Item.described` drives the `Described` badge;
  `CaptionIndexed` updates the visible badge live without rebuilding the list.
- **Copy text (OCR)** is the explicit clipboard action for image rows. It calls `copy_text` and is
  shown only when OCR text exists. Rows and More Info may display OCR text, but it must not be
  written to logs or included in the outward `Search` response.
- The row menu must build its model in the popover's `show` handler, not only in
  `MenuButton::activate`; otherwise the popover can open empty. VLM result pages use unique
  navigation tags (`vlm-N`) so pushing a result from an open image preview cannot trigger
  `AdwNavigationView` duplicate-tag warnings.
- `present_preview` must only push. Do not restore the old `pop_to_tag("main")`: Back/Escape on a
  VLM result has to return to the image preview. Escape uses `pop_subpage` (one level);
  `ShowHistory` and Settings use `close_subpage` (reset to main).
- The image preview sizes a `GtkPicture` to `image × zoom` inside a scrolled window. Crop
  coordinates are display coordinates divided by zoom; keep `src/image_edit.rs` as the single
  mapping/encoding path. Copy image uses normal `SetClipboardImage` semantics: a full copy keeps
  the original bytes/format so its SHA-256 dedupes, a crop is encoded as PNG and becomes a new
  history row. Non-PNG full copies use `SetClipboardImageMime`; if the old extension lacks it, the
  app converts to PNG and uses `SetClipboardImage`. The extension sniffs/validates the MIME; do
  not hardcode `image/png`. Save As must never write over the item's manager-owned path.
- Probe findings on the target machine: code, Markdown (tables/documents/UI/handwriting), LaTeX,
  receipt JSON and read-text (including rotated text OCR missed) are strong; CSV mangles thousands
  separators and chart values, and translation of short French/German phrases is unreliable.
  Descriptions are useful but sometimes thin; search captions are mostly useful but can
  transcribe instead of describe. Do not wire CSV or translation into the manager without
  re-testing.
- Hotkey editing goes through the extension's GSettings: `GetHotkeys`/`SetHotkey`/`ResetHotkey`
  on `org.clipshot.Shell`, not a second schema copy in the app. `PauseHotkeys(true)` must wrap a
  recording session or Print/history presses will fire instead of being captured. Conflict
  scanning covers GNOME Shell, WM and media-key schemas only; arbitrary third-party shortcuts
  are not detectable. Modifier-only keys (Super alone is the overview key) are rejected by the
  recorder because they are not usable global accelerators. **Restore GNOME screenshot
  shortcuts** resets the three system bindings and clears clipshot's conflicting screenshot
  hotkeys.
- Global keybindings must include `Shell.ActionMode.POPUP`. GNOME sets the action mode to
  `POPUP` while a top-bar menu, quick-settings/notification popover or app-indicator menu is
  open; `NORMAL | OVERVIEW` alone makes the capture/OCR/clipboard-manager hotkeys dead until
  the menu closes.
- No capture action or manager presentation may close `Main.panel.menuManager.activeMenu`. Users
  may intentionally screenshot or OCR a menu, and the manager must not override that choice.
  Region/window/monitor captures leave it open (monitor output includes it); the manager presents
  behind it and can stay unfocused until the menu is dismissed, then receives focus. Do not
  reintroduce `_closeMenus()`.
- GObject widget subclasses in the extension must use `GObject.registerClass` and `_init`.
  A plain `constructor()` on `PanelMenu.Button` throws
  `Tried to construct an object without a GType`.
- libadwaita's version functions assert that GTK is initialized. `--doctor` calls
  `gtk::init()` before querying `adw::major_version()`.

## Reporting

If a test fails, report the exact command and output. If a platform constraint blocks the
work, stop and report; do not invent an XWayland/`xdotool` workaround. Do not claim a stage
is done without the manual check.
