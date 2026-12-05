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

**Decision:** Event-driven detection. The extension notifies the app; the app pulls. There is
currently no polling or popup-open refresh fallback.

**Consequences:** Instant detection, no idle wakeups. `owner-changed` fires when the selection
source object changes; Wayland creates a new source per copy. If the same source updates in
place (rare, mostly XWayland), the change may be missed; a popup-open pull would be the future
safety net.

## ADR-003 — Capture in the extension; portal fallback deferred

**Context:** `org.gnome.Shell.Screenshot` D-Bus is allowlisted to the portal and media-keys
daemon; an extension's D-Bus call is denied. A normal client cannot draw a reliable global
overlay on GNOME Wayland. The portal's interactive screenshot writes a file into Pictures and
shows the full GNOME UI.

**Decision:** The extension draws a St selection overlay and calls the `Shell.Screenshot`
GObject in-process, returning PNG bytes. Capture modes: region, active window, full screen,
active monitor. Full screen is D-Bus-only with no menu/hotkey. The portal fallback remains
design notes; it is not implemented, so capture requires the extension.

**Consequences:** Exact ShareX/Snipping-Tool-style modes and no extra permissions. The
screenshot tool saves its own PNG to `~/Pictures/clipshot` (an explicit product decision).
The extension uses a short-lived `$XDG_RUNTIME_DIR` file because `Shell.Screenshot` would not
reliably fill a memory stream; it deletes that file before returning. Window/monitor capture
cannot be reproduced by the portal, and without the extension capture reports an error instead
of guessing.

## ADR-004 — Plain `gtk4-rs` + libadwaita, one window

**Context:** The brief specified relm4 and separate popup/history windows. The product is one
searchable list; relm4's component layer adds concepts without a runtime benefit.

**Decision:** Plain `gtk4-rs` + libadwaita. One pre-created `AdwApplicationWindow` with a
`GtkListBox` history page, filters, in-window preview and settings pages. `relm4` removed.

**Consequences:** Fewer dependencies and less UI code. Focus/paste remains a hard gate; if
reliable focus cannot be achieved, the fallback is a shell-native quick picker (GCH style)
while the GTK window remains the manager. The formal four-app paste matrix is still pending.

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
back to the image's stored OCR text.

**Consequences:** v1 is complete for the brief's semantic search. The downloaded model set is
about **855 MiB / 896 MB** on disk (310 MB text, 530 MB projector, 30 MB OCR), not 1 GB
per component.
Skipping the unused audio encoder saves ~0.4 GB of VRAM; video has no separate encoder. The VLM
never touches the OCR path.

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

**Consequences:** `busctl` works as specified and a second instance exits. The desktop entry
activates the resident app with `clipshot --show` (a `ShowHistory` D-Bus call); GApplication's
own desktop activation is not used.

## ADR-010 — SQLite dedupe and retention

**Decision:** SHA-256 unique; duplicate copies bump `ts`/`source_app` and repair a stale `path`.
FTS5 external content with explicit triggers. `Forget` deletes the row, FTS entry, vector and
manager-owned image copy; it never deletes a `~/Pictures/clipshot` file. Image rows keep the
thumb, manager-owned full-resolution path and OCR text for search, row previews, More Info and
the explicit **Copy text (OCR)** action; full image bytes are not in SQLite. Full OCR visibility
is described in ADR-029. Text rows live forever. Unpinned image history is capped at 500 rows /
2 GiB and pruned oldest-first; pinned rows are exempt.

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
Region and OCR work in the real session; window/monitor still need a real-session check after
keybinding changes. Mixed fractional scaling is not formally verified and must be tested before
claiming per-monitor HiDPI support.

## ADR-012 — Paste shortcut defaults to Shift+Insert

**Context:** GCH uses Shift+Insert keycodes; Pano uses Ctrl+V keyvals; the brief says Ctrl+V.

**Decision:** Implement both, configurable in the extension schema (`paste-shortcut`). The
nested key-catcher test showed Shift+Insert works and Ctrl+V via keyvals did not; both now use
Linux keycodes, and **Shift+Insert is the default**. It works in terminals, GTK and Qt. The
formal four-app real-session matrix is still not recorded.

**Consequences:** Ctrl+V remains available in the schema, but Shift+Insert is the reliable
choice until the four-app matrix proves otherwise.

## ADR-013 — Secrets filtering at two layers

**Decision:** The extension rejects any clipboard advertising `x-kde-passwordManagerHint` before
data crosses D-Bus. The app additionally applies configurable excluded-app, regex-category and
Luhn card filters plus text/image size caps. The switches and exclusion list live in Settings and
`${XDG_CONFIG_HOME}/clipshot/config.json`; built-in patterns are in code, and custom patterns
remain in the config file.

**Consequences:** Password-manager secrets are stopped as early as possible. Pattern misses are
still possible, so the product must not write clipboard contents to logs. See
`docs/SECURITY.md`.

## ADR-014 — License deliberately undecided

**Decision:** No license field or LICENSE file until the owner chooses. Agents must not add one.

## ADR-015 — Screenshot tool and clipboard manager are separate

**Context:** The initial implementation made screenshots insert their own history row. The owner
wants three distinct tools: screenshot, OCR, clipboard manager. History must be a consequence of
copying, not of the screenshot tool writing the database.

**Decision:** Screenshot actions (`Print`, `Shift+Print`, `Alt+Print`) only save a PNG
to `$XDG_PICTURES_DIR/clipshot` and copy image/png to the clipboard. The extension reports the
clipboard change and the clipboard manager ingests it like any other copied image: manager-owned
full-resolution copy, thumbnail, OCR text, image vector, history row. OCR is a single
region action (`Super+Shift+T`) that copies text and creates a text-only item without saving an
image. Full-screen capture remains a D-Bus method but has no menu entry or hotkey.

**Consequences:** The screenshot tool cannot create history if the manager is paused, if the
clipboard copy fails, or if the extension is not loaded. The manager sees any application's
copied image, not just clipshot's. Screenshot files remain user-visible in Pictures; the manager
keeps an independent full-resolution copy so history survives moving or deleting them. The
database never holds full image bytes. Screenshots have two search indexes — FTS over stored OCR
text and an image vector — and `embed_image` falls back to the OCR-text vector if the projector is
missing. The screenshot tool also asks the extension for transient sound + preview feedback;
that failure is non-fatal.

## ADR-016 — Screenshot feedback and selector retry live in the extension

**Context:** After a capture the user needs confirmation. A GTK popup would be a second window,
could steal focus, and would not overlay the shell cleanly on Wayland.

**Decision:** `ScreenshotFeedback(png: ay)` asks the extension to play
`Meta.SoundPlayer.play_from_theme('screen-capture')` and draw a rounded `St.ImageContent`
preview at the bottom-right of the primary monitor for ~2.4 s. No preview file is written.
The same full-stage region selector treats a right-click during a left-button drag as "discard
this rectangle and keep selecting"; Escape still cancels the whole selector.

**Consequences:** The app stays the capture/storage owner while the extension owns transient
shell UI. Feedback is best-effort: if the extension is old or absent, the screenshot still
saves and copies. The preview is transient and never enters the database.

## ADR-017 — Clipboard manager previews are in-window navigation pages

**Context:** The manager is a quick picker. A second window or a floating dialog can stack
behind the main window, steal focus, and break the one-window model. The first preview
implementation used a separate transient window; it could sit behind the manager in a nested
session.

**Decision:** The main content is an `AdwNavigationView`. The history list is the `main` page;
text and image previews are pushed as a `preview` page with a native back button. Escape pops
the preview, and Escape on the main page hides the window. The image preview reads the
manager-owned full-resolution file; the text preview shows the full stored text. Copy is an
explicit action that sets the clipboard without pasting.

**Consequences:** One window, native back navigation, no stacking races and no second process.
The preview page replaces the list while open, so another item cannot be selected until the
user goes back. A missing image falls back to the stored thumbnail or an unavailable state.
Image OCR appears as a truncated row preview and in full on More Info; see ADR-029.

## ADR-018 — Embedding status is event-driven, not polled

**Context:** The manager should show that a new screenshot or text item is not searchable yet
while its embedding is being computed. Polling the model or a percentage bar would be fake
progress. Marking every unindexed row with an indefinite spinner would be worse after a restart.

**Decision:** The `vectors` table is the durable source of truth; `Item.embedded` is computed
with `EXISTS` in the history queries. `AppHandle` keeps an in-memory `EmbeddingState` map only
for work that is in flight or failed in this process. `embed_item`/`embed_image_item` send
`UiCommand::EmbeddingChanged { id, state }` when a task starts and finishes; the UI updates the
row status and the footer spinner in place. The permanent text after the source and time is
`Indexed`, `Not indexed`, `Index failed`, or `Indexing…`. The row keeps its selection and scroll
position because no full list rebuild is needed.

**Consequences:** No polling, no invented percentages, no completion timer, and no endless
spinner after a restart. A warm GPU embed can finish before the manager window renders; the
permanent `Indexed` text is still visible when the list is built, so no transient badge or
minimum-display hack is needed. A failed or interrupted item remains `Not indexed` rather than
pretending to be searchable. Status in the map is process-local by design; the database flag
survives restarts and is what the list uses when it is rebuilt. A later copy or `--backfill`
can retry indexing.

## ADR-019 — App icon, desktop entry and `--show` activation

**Context:** GNOME associates a running window's dash icon with a desktop file. clipshot is a
resident systemd service started hidden, so without a desktop entry the app identity is not
visible in the dash/app grid, and clicking an icon could do nothing. The owner supplied a
line-art logo as PNG and SVG; the final PNG is the black clipboard design.

**Decision:** Install the app as `org.clipshot.App` everywhere: GTK application ID, window icon
name, desktop file `org.clipshot.App.desktop`, `StartupWMClass`, and icon theme name. Install
the full-color app icon as 256/512 PNGs plus a symbolic clipboard for the panel; the panel
button uses `org.clipshot.App-symbolic` so it inherits the shell foreground color. Do **not**
install a full-color scalable `org.clipshot.App.svg`: GNOME prefers it at app-grid sizes, and
the old one produced a small clipboard inside a dark tile. The PNGs use the owner's black
clipboard source, fill the icon height and keep the outside transparent. The desktop entry runs
`clipshot --show`, which calls `ShowHistory` on the resident process over D-Bus and exits, or
starts normally with the window visible if the service is not running.

**Consequences:** The dash, app grid, window and panel button use one stable identity. Clicking
the app icon opens the same history window without a second resident process. The app grid
shows the big transparent clipboard rather than a small glyph on a tile. The checked-in icon
files live in `assets/` and are installed by `scripts/install.sh`. Renaming the app ID, icon
name or desktop file requires updating all of them together. Replacing the panel icon changes
`extension.js` and therefore needs one logout/login on Wayland.

## ADR-020 — Panel button follows the resident app

**Context:** The panel button belonged to the extension, not the app. Choosing Quit stopped the
resident process but left the button in the panel, so its screenshot, OCR and History actions
silently failed until the app was started again. The stale button looked functional.

**Decision:** Watch `org.clipshot.App` with `Gio.bus_watch_name`. Add the panel button and its
hotkeys when the name appears, and remove them when it vanishes. Keep the extension's
`org.clipshot.Shell` service exported for the next app start. Starting the service or the
desktop entry makes the app own the name again and restores the button.

**Consequences:** Quit now behaves like quitting a tray app: the button disappears and no dead
actions remain. A crash also hides the button until systemd restarts the service
(`Restart=on-failure`). During logout the panel can dispose its actors before the bus watch
fires, so the extension tracks the indicator's `destroy` signal and must not touch a disposed
actor.

## ADR-021 — File-manager-style multi-select and batch actions

**Context:** Single-click activation pasted text or opened an image preview. Ctrl/Shift clicks
still activated, so there was no way to build a multi-selection and forget several rows at once.
A plain `GtkListBox` in multiple-selection mode is not enough: with `activate-on-single-click`
enabled, GTK bypasses its Ctrl/Shift selection path on a single click and activates instead.

**Decision:** Use `GtkListBox` with `SelectionMode::Multiple` and a capture-phase click
controller that flips `activate-on-single-click` per press. A plain press enables activation
(GTK selects and activates), while a Ctrl/Shift press disables it so GTK applies toggle or range
selection without activating. `row_activated` turns a plain-clicked row into the sole selection
before pasting or previewing. Ctrl+A selects all visible rows, Delete and Escape act on the
selection, and a selection bar plus the row menu expose Copy (text rows only), Pin/Unpin and
Forget. Batch Forget uses `Db::forget_many` in one transaction; batch pin uses
`Db::set_pinned_many`.

**Consequences:** The manager behaves like a file manager for Ctrl+click, Shift+click and
Ctrl+A, while keeping single-click paste/preview. Selection survives a pin refresh but not a
forget. Batch Copy joins text rows with newlines and never includes image OCR. The per-press
`activate-on-single-click` toggle is required by GTK; removing it restores the
Ctrl/Shift-clicks-activate bug.

## ADR-022 — Settings is an in-window maintenance page

**Context:** Database health, embedding coverage and llama-server state were only visible in the
journal, `--doctor` or SQL. Users need a safe place to check integrity, recover missing vectors,
rebuild FTS, compact the database and stop/restart the embedding child without a second app or
manual systemd commands.

**Decision:** Add a lazily-built Settings page to the existing `AdwNavigationView` (main menu or
`Ctrl+,`). It is a status dashboard plus explicit maintenance actions: quick_check, foreign-key
and vector-size checks, missing-image detection, VACUUM/optimize, FTS rebuild, missing-vector
reindex, and start/restart/stop of the embedding server. DB checks and maintenance run on
`spawn_blocking`; reindex and server actions run on the Tokio runtime and post progress/status
events to the GTK thread. Reindex uses the same image-first/OCR-fallback embedding path as
ingestion. Hotkeys remain in GSettings; the embedding idle timeout is in `config.json`.

**Consequences:** There is still one window and no second process. The page can report and
repair common search/index problems, and stopping the server frees RAM/VRAM without disabling
the manager. Reindex is idempotent because it only targets rows without vectors; failures leave
the row marked `Index failed` and can be retried. Destructive original-file deletion is still
not exposed: Settings never touches `~/Pictures/clipshot`.

## ADR-023 — Embedding server auto-sleeps when idle

**Context:** The llama-server child keeps the embedding model loaded in RAM/VRAM after the last
search. A manual Stop existed, but leaving it resident indefinitely wastes memory.

**Decision:** Add `llama_idle_minutes` to `config.json` (default 10, `0` disables). An
`AppHandle` monitor ticks every 30 seconds and calls `Infer::sleep_if_idle`, which stops the child
only when no embedding request is active and the last request is older than the timeout. Every
embedding request takes an active-request guard and refreshes the timestamp. The Settings page
has a `Sleep after` spin row; changes are written atomically to `config.json` (`0600`) and applied
live. The next embedding/search starts a fresh server.

**Consequences:** Idle VRAM/RAM is released without disabling the manager; the first request
after sleep pays the model load cost again. A long embedding cannot be interrupted by the idle
monitor, and setting the value to `0` keeps the old keep-alive behavior. There is still no
failure backoff.

## ADR-024 — Hotkeys are edited through the extension, not a second schema

**Context:** The five global hotkeys live in the extension's GSettings schema. The app cannot rely
on that schema being in the default GSettings search path, and setting a key does not remove an
existing GNOME binding (PrintScreen was the real example). Users need a safe editor and a way to
restore system bindings.

**Decision:** Add `GetHotkeys`/`SetHotkey`/`ResetHotkey`/`PauseHotkeys` to `org.clipshot.Shell`.
The app records accelerators in the focused window after pausing clipshot's bindings, then writes
them through the extension's own `Gio.Settings`; changes apply live. The app compares canonical
accelerators with the other clipshot hotkeys and with GNOME Shell, WM and media-key schemas and
shows warnings. The editor offers per-row reset and a **Restore GNOME screenshot shortcuts** action
that resets the three GNOME screenshot keys and clears conflicting clipshot screenshot hotkeys.
`0`/Backspace clears a clipshot binding. Modifier-only keys are rejected (Super alone is GNOME's
overview key), and the editor requires Shift, Ctrl, Alt or Super plus a key, or a
function/Print key, for a new binding.

**Consequences:** There is one source of truth for hotkeys and no duplicate schema installation.
The manager can warn about known system conflicts without pretending to detect every third-party
app. Restoring system screenshot shortcuts intentionally disables clipshot's screenshot hotkeys
so the chosen GNOME binding wins; the user can then assign non-conflicting clipshot keys. GNOME
still only loads extension code/schema changes after logout/login.

## ADR-025 — The VLM is an optional, additive probe

**Context:** The 850M VisionPsy2 model is small enough to run locally, but it may not be reliable
enough to justify product UI or an index change. The VLM must never degrade the existing OCR and
embedding search.

**Decision:** Build a probe first (`src/vlm.rs` + `examples/vlm_probe.rs`). It runs a separate
`llama-server` child (`qwen35` + `qwen3vl_merger`) and prints action output and timings only when
invoked manually. No UI, database, FTS, or vector path is wired to it. If it ships later, image
actions are on-demand previews, and captions use separate `captions`/`caption_vectors` tables and
extra weighted RRF lists; OCR text and item vectors are never replaced. Captions stay opt-in,
low-weight and clearable.

**Findings (target GPU; synthetic fixtures, real screenshots and handwriting):** code, Markdown
tables/documents/UI, LaTeX, receipt JSON, and read-text are strong; read-text recovered rotated
text that OCR missed and transcribed a full page of cursive handwriting with one substantive word
error, where OCR produced dozens. Search captions are usually useful, but sometimes transcribe
instead of describe. Descriptions are useful but sometimes thin. CSV ignores quoting for thousands
separators and invents chart values; translation is unreliable even for short French/German
phrases. Warm latency is ~0.2–3.0 s and the child uses ~1.2 GB VRAM; the first request includes
server start/model load.

**Consequences:** Candidate product actions are Markdown, code, LaTeX, JSON, read text, describe
and opt-in search captions. CSV and translation stay probe-only until re-tested. The VLM remains
easy to remove: delete the model, the module/hooks, or the caption tables without touching OCR or
embedding search. The probe led directly to ADR-026.

## ADR-026 — VLM actions and captions are additive product features

**Context:** The probe showed that code, Markdown, LaTeX, JSON, read-text and handwriting are
useful, while CSV and translation are not reliable at 850M. Search descriptions are promising but
can be wrong, so they must never replace OCR or image vectors.

**Decision:** Ship on-demand image actions for **Markdown, code, LaTeX, JSON, read text and
describe**. Every action opens a read-only preview with Copy; results are not written to history
automatically. Remove CSV and translation from the product action enum. Ship search descriptions
as an opt-in, off-by-default feature:

- `captions`, `captions_fts` and `caption_vectors` are separate tables; `items.text`, `vectors`
  and the item FTS triggers are unchanged.
- A background worker describes images that lack a caption. The default `sparse` mode only
  targets images whose OCR text is missing or under 80 characters; **Describe every image** is a
  per-user opt-in. The caption prompt explicitly asks for English, while EmbeddingGemma-2 text
  embeddings are multilingual, so caption vectors can still match non-English queries
  semantically.
- Search fuses caption FTS and caption vectors at weight `0.5` alongside OCR FTS and item
  vectors at `1.0`. Disabling or clearing descriptions restores exactly the old two-list fusion.
- Captions are not displayed on rows or returned by Search. A `Described` badge marks image rows,
  and the explicit **More Info** page can show the caption, its model/prompt version and its
  vector size. OCR text is independent and visible in manager rows/More Info (ADR-029).
- The VLM is a second lazy `llama-server` with its own idle timeout (default 3 minutes),
  Settings start/stop, and explicit shutdown. The embedding child is independent.
- Settings exposes image actions, search descriptions, sparse/all coverage, generate/clear,
  model/server status and idle timeout. `--doctor` reports VLM readiness and `--backfill`
  generates descriptions when the toggle is enabled.

**Consequences:** The VLM cannot degrade baseline search; a bad caption gets a half-weight vote
and can be cleared. Actions remain preview-first because model output is untrusted. CSV and
translation are intentionally absent; freeform image questions and batch VLM actions are
deferred. The feature is removable by deleting the model, disabling the toggles, clearing the
caption tables, or removing `src/vlm.rs` and its hooks. **Clear** also turns *Search
descriptions* off so the background worker cannot immediately recreate the removed captions;
enabling the toggle starts a fresh pass (the Generate button is enabled once it is on).

## ADR-027 — Image preview is an interactive canvas

**Context:** The old image preview was a static `GtkPicture`. Users need zoom, pan, image copy,
cropping and Save As, and a VLM result opened from the preview used to replace it because
`present_preview` popped to the list first.

**Decision:** Render the preview as a `GtkScrolledWindow` + `GtkPicture` sized to
`image × zoom`, with a floating toolbar for Fit, 1:1, zoom, Copy, Crop and Save As. Drag pans the
scroll adjustments; the mouse wheel zooms. Crop mode overlays a selection on the picture and maps
display coordinates back to source pixels; copy/save act on the selection without modifying the
original. Copy uses the normal clipboard image path (`SetClipboardImageMime` for non-PNG
originals, `SetClipboardImage` for PNG/crop/fallback); a full image keeps its original
bytes/format (so it dedupes by SHA) and a crop is PNG (so it becomes a new row). Save As uses
`GtkFileDialog` and refuses to overwrite the managed copy. Previews are pushed one navigation
level at a time, so Back returns to the image preview; Escape pops one level, while
`ShowHistory`/Settings still reset to the list. Pure crop/encode helpers live in
`src/image_edit.rs`.

**Consequences:** The original manager image is never edited. Copying a crop intentionally adds a
new image history row; saving does not. Very large images can make decode/encode slow, so those
operations run off the GTK thread. EXIF-rotated photos remain a quality risk until orientation is
normalized. Fit is recalculated on first map; window resizes keep the current zoom until the user
presses Fit.

## ADR-028 — Ingest, captions and maintenance make forward progress safely

**Context:** The first implementation could interleave two clipboard pulls, leave a partial
managed image after a crash, starve newer rows behind batches of failed reindex/caption
candidates, and let a concurrent clear leave an orphan caption vector. The manager also queued a
semantic embedding for every keystroke and re-decoded each thumbnail on every refresh.

**Decision:** Apply the narrowest fix at each boundary:

- clipboard pulls are serialized with a Tokio ingest lock, and paused state is re-checked after
  acquiring it;
- managed images are decoded for the thumbnail before writing, written through a private
  temporary file plus fsync and rename, and unreferenced files are removed only when they match
  clipshot's `<64 hex>.<ext>` naming pattern;
- reindex, caption backfill, the caption worker and the Settings caption batch walk rows by an
  increasing id cursor, so a failed row cannot hide newer rows behind the batch limit;
- caption vectors are inserted only while their caption row still has the same text; a generation
  checks the caption epoch again after the model call, serializes the worker/batch on a task lock,
  re-checks the current prompt version, and removes only the caption text it wrote, so a
  concurrent clear or regeneration cannot leave searchable orphan/stale data. **Clear** disables
  automatic descriptions; an explicit toggle or Generate starts them again;
- the semantic query is debounced by 140 ms, thumbnails are cached by item id and a content
  fingerprint, and clipboard images are decoded once for thumbnail plus OCR.

**Consequences:** A slow OCR pass delays a later copy instead of committing out of order. A crash
or failed insert cannot leak storage, and maintenance always eventually reaches the end of the
history. The manager stays responsive while typing and does not retain copied text for self-write
detection (only its SHA-256). These are internal invariants; the D-Bus and database schemas are
unchanged.

## ADR-029 — Image OCR is visible in the manager

**Context:** OCR was originally hidden everywhere, with only character counts in More Info. That
made image rows look identical (`[image]`) and forced users to open an image or use the explicit
Copy action to see what text was recognized. The same OCR is already used for search (and as the
embedding fallback when the image projector is unavailable).

**Decision:** Image rows show a truncated OCR preview (at most five lines and a small character
cap), falling back to `[image]` when no text was recognized. More Info shows the full OCR text in
a selectable row with a copy button. The explicit **Copy text (OCR)** row action remains. The
outward `Search` D-Bus method keeps returning `[image]` for image rows, and OCR text is never
written to logs.

**Consequences:** Recognized text is visible at screen-reading time, like copied text rows, but
not exposed through the Search API or journal. Rows stay compact because they reuse the normal
two-line preview. Tests and documentation now distinguish `display_text` (outward) from
`row_text` (manager UI).

## ADR-030 — Secret filters are independently configurable

**Context:** All secret filters were always enabled and only editable by hand in `config.json`.
Users could not exclude applications from the UI, and a filter that was useful for one class of
data (for example card numbers) could be undesirable for another (for example broad
password-assignment matches).

**Decision:** Add a **Privacy and filtering** group to Settings with independent switches for
excluded applications, API keys, PEM blocks, JWTs, password assignments and card numbers, plus an
excluded-applications entry field. Built-in regexes live in `src/secrets.rs`; custom regexes stay
in `config.json` and always apply. Legacy configs that listed the old built-in regexes in
`patterns` are migrated on load. Changing a switch rebuilds a `SecretFilter` and swaps it under a
mutex; a poisoned lock fails closed. Text and image size limits remain always on.

**Consequences:** The defaults stay fully protective, while users can accept a specific
false-negative trade-off without disabling every filter. Settings writes the same private
`config.json`, and excluded-app entries are trimmed/deduplicated. Custom-regex errors fail the
settings action rather than silently skipping a filter.

## ADR-031 — OCR completion has its own confirmation sound

**Context:** Screenshot capture already plays the shutter sound and shows a preview, but OCR had
no feedback. The clipboard changed silently, so users had to paste or open the manager to know
whether recognition finished and succeeded.

**Decision:** Add an extension-only `OcrFeedback()` method that plays the `complete` theme sound
with no preview. The app calls it only after OCR returns non-empty text, the text row is stored,
and `SetClipboardText` succeeds. Cancelled selections, capture errors and empty OCR results stay
silent. The app never plays audio itself; the extension remains the feedback authority.

**Consequences:** OCR gives immediate confirmation at the moment its result is usable, without
adding a preview window or a second notification path. A session without audio fails soft, like
the existing screenshot sound. Because this changes `extension.js`, the real session needs one
logout/login to load the new method.

## ADR-032 — Capture and manager actions keep panel menus open

**Context:** The extension closed `Main.panel.menuManager.activeMenu` before every capture and
before opening the manager. That removed quick settings and the notification list from region
screenshots and OCR. It also stopped users from intentionally capturing a menu with window,
monitor or screen capture and contradicted the manager's job of leaving the desktop unchanged.

**Decision:** No capture action and no manager presentation closes an active panel menu. Region
screenshots and OCR stack their selector above the menu and leave it open. Window/monitor/screen
captures leave it open too; monitor and screen output include its pixels. The manager window is
presented without dismissing the menu. Because the menu keeps the shell's modal grab, the manager
can stay unfocused until the user dismisses the menu, at which point it receives focus.

**Consequences:** Users can screenshot or OCR menus deliberately. The region selector has one more
actor beneath it, but input still goes to the top grab; the nested shell confirms two stacked
modals and a clean return to one after selection. Menu-open captures include the menu text
(verified with quick settings and the notification/date menu), and the manager focuses after the
menu closes. Do not reintroduce an unconditional or per-mode menu close.
