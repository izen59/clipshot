# Architecture

## Goal

One resident program that records clipboard text and images in SQLite, searches them with FTS5
plus 256-d embeddings, provides separate screenshot and OCR tools, and puts the result back on
the clipboard. Text history is kept indefinitely; unpinned images are capped and aged out.

The GNOME extension and the Rust process are **one product split across a mandatory trust
boundary**, not a frontend/backend pair.

## Process model

| Component | Process | Owns |
|---|---|---|
| GNOME Shell + extension | inside gnome-shell (already running) | clipboard access, global hotkeys, panel, selection overlay, screenshot capture, paste injection |
| `clipshot` | one resident process | SQLite/FTS/vectors, search, OCR, embeddings, GTK window, llama supervision |
| `llama-server` | optional child | text/image embeddings; optional VLM actions and captions |

The app is started by a `systemd --user` unit with `Restart=on-failure`. It is not
D-Bus-activated; `zbus` owns `org.clipshot.App`. A second plain instance exits; `clipshot
--show` calls the resident app's `ShowHistory` over D-Bus and exits, or starts normally with
the window visible if the service is down.

`GtkApplication` runs with `NON_UNIQUE` because zbus owns the app's bus name. A single
`AppHandle` holds an unbounded command channel to the GTK main loop, the DB handle and the
paused flag.

## D-Bus

### `org.clipshot.App` — `/org/clipshot/App`

| Member | Signature | Purpose |
|---|---|---|
| `Capture` | `()` | screenshot: interactive region |
| `CaptureWindow` | `()` | screenshot: active window |
| `CaptureScreen` | `()` | screenshot: full desktop |
| `CaptureMonitor` | `()` | screenshot: active monitor |
| `ShowHistory` | `()` | present the window |
| `ShowHistoryFor` | `(s)` | present with a query |
| `OcrRegion` | `()` | OCR a selected region, text-only |
| `Search` | `(su) -> a(ssd)` | id, display text (`[image]` for images), score |
| `Pause` / `Resume` | `()` | stop/start recording |
| `Pinned` | `(sb)` | pin/unpin |
| `Forget` | `(s)` | delete row + FTS + vector + manager image copy |
| `Quit` | `()` | stop the resident process |
| `NotifyClipboardChanged` | `(s)` | extension tells the app to pull |
| `Paused` | property `b` | current recording state |

All of these are implemented. `CaptureScreen` has no menu entry or hotkey; full-screen capture
remains available over D-Bus for tests and future UI.

### `org.clipshot.Shell` — `/org/clipshot/Shell`

| Member | Signature | Purpose |
|---|---|---|
| `CaptureRegion` | `-> ay` | PNG bytes after drag selection |
| `CaptureWindow` | `-> ay` | PNG bytes of focused window |
| `CaptureScreen` | `-> ay` | PNG bytes of whole desktop |
| `CaptureMonitor` | `-> ay` | PNG bytes of active monitor |
| `GetClipboardFormats` | `-> as` | MIME types currently on the clipboard |
| `GetClipboardData` | `(s) -> ay` | raw bytes for one MIME type |
| `SetClipboardText` | `(s)` | set text via the shell's clipboard |
| `SetClipboardImage` | `(ay)` | set PNG/JPEG/WebP/BMP image bytes via the shell's clipboard (MIME sniffed) |
| `SetClipboardImageMime` | `(ays)` | set image bytes with an explicit supported MIME (used for format-preserving full copies) |
| `ScreenshotFeedback` | `(ay)` | play the shutter sound and show the temporary preview |
| `OcrFeedback` | `()` | play a short confirmation sound after successful OCR |
| `Paste` | `(s)` | set text, restore target focus, inject paste |
| `GetHotkeys` | `-> a(sas)` | current clipshot accelerators |
| `SetHotkey` | `(sas)` | update one clipshot hotkey |
| `ResetHotkey` | `(s)` | restore one clipshot hotkey default |
| `PauseHotkeys` | `(b)` | disable/enable clipshot global bindings while recording |

The app **pulls** data; the extension never pushes blobs unasked. This mirrors the mature
CopyQ approach and supports images without temp files.

## Clipboard flow

```
Meta.Selection owner-changed
  -> extension caches source_app = focus_window.get_wm_class()
  -> extension calls app.NotifyClipboardChanged(source_app)
  -> app calls GetClipboardFormats()
  -> reject if x-kde-passwordManagerHint is present
  -> if an image/* format exists, prefer it (png first); otherwise request text/plain
  -> image: hash, keep an independent full-resolution copy, thumbnail, OCR text, vector
  -> text: hash, insert/dedupe in SQLite; FTS trigger indexes it immediately
  -> enqueue embedding asynchronously
```

No polling. Wayland creates a new selection source per copy, so repeated copies from the same
app still emit `owner-changed`. XWayland or same-source in-place updates may be missed; no
popup-open fallback pull is implemented.

Self-copy suppression:

- the extension skips notifying while it is setting **text** (paste/OCR result);
- it deliberately does **not** suppress `SetClipboardImage`/`SetClipboardImageMime`, because the
  manager must ingest a just-copied screenshot or image;
- the app ignores a pulled text value whose SHA-256 equals the text it just wrote, with a short
  expiry. It stores only that hash, never the copied text, so a fast genuine user copy is not
  lost and the app does not retain clipboard contents in memory.

Images are preferred when both are offered, because the clipboard manager is expected to show
the picture. Screenshots advertise only `image/png`. Rich text without an image still takes the
text/plain path.

## Capture flow

Modes map to `Shell.Screenshot` GObject methods:

| Mode | Call |
|---|---|
| Region | own St overlay (physical stage coords) → `screenshot_area(x,y,w,h,stream)` |
| Window | `screenshot_window(include_frame, include_cursor, stream)` |
| Screen | `screenshot(include_cursor, stream)` |
| Monitor | `get_current_monitor()`/`get_monitor_geometry()` → `screenshot_area(...)` |

Only region, window and monitor are exposed in the menu/hotkeys; screen capture remains a
D-Bus-only method. The extension writes the PNG to a short-lived file under `$XDG_RUNTIME_DIR`
(a memory stream did not reliably receive `Shell.Screenshot` output on this build), reads the
bytes, and deletes the file in a `finally` block before returning `ay`. The app then saves it to
`~/Pictures/clipshot` as `clipshot-YYYY-MM-DDTHH:MM:SS.png` in local time, adding a numeric
suffix if two captures share a second.

Hide the popup/menu first; wait ~150 ms so shell menus are not in the pixels. For window
capture, use the previously focused window if clipshot's own window is focused.

The extension is required for capture. The portal fallback described in earlier drafts is not
implemented; without the extension the app reports a capture error instead of silently
capturing the wrong thing.

Screenshot tool (region/window/monitor):
capture PNG → save it to `$XDG_PICTURES_DIR/clipshot` (`0600`) → copy `image/png` through
`SetClipboardImage` → `ScreenshotFeedback(bytes)` plays the `screen-capture` sound and shows a
small preview at the bottom-right for ~2.4 s. **No database, OCR or embedding work happens
here.** The extension must not suppress `owner-changed` for this copy. Full-screen capture is a
D-Bus-only method with no menu/hotkey.

OCR region capture shares the selector but stops after text recognition: the app stores the text
as a normal item, puts it on the clipboard, and only then calls `OcrFeedback()` so the extension
plays a short `complete` sound. Nothing is played when selection is cancelled or OCR finds no
text.

The region selector is a full-stage modal widget. While dragging, a right-click clears the
current `_start`/`_last`, hides the rubber band and keeps the selector open so the next left
drag starts a fresh region; Escape cancels the selector.

The selector stacks above an open panel menu instead of closing it. No capture mode closes the
menu: region screenshots and OCR keep quick settings, the notification list or the clipshot menu
visible behind the dim overlay and still open after selection; window and monitor captures leave
it in place, so monitor output includes it. The manager also leaves the menu open and may present
behind it until the menu is dismissed.

Clipboard manager:
`owner-changed` → `NotifyClipboardChanged` → `GetClipboardFormats`/`GetClipboardData` → text or
a supported raster image (PNG/JPEG/WebP/BMP). Images win over text representations. For an image:

1. SHA-256 over the exact clipboard bytes, dedupe;
2. sniff the real format and write an independent copy to
   `$XDG_DATA_HOME/clipshot/images/<sha256>.<ext>` (`0600`), preserving the original bytes and
   extension. The write goes to a private temporary file, is fsynced, and is renamed into place;
   no hardlinks: the manager copy and `~/Pictures/clipshot` are fully independent;
3. downscale a WebP thumbnail (the image is decoded once and the same pixels feed OCR);
4. OCR for search and the explicit **Copy text (OCR)** action. The manager rows use
   `Item::row_text` (OCR preview); the outward `Search` method keeps using `Item::display_text`
   (`[image]` for images);
5. insert the row (thumb, managed path, OCR text, source, hash);
6. embed the image (OCR text is the vector fallback), prune old unpinned images, remove
   unreferenced manager-named files, refresh the UI.

Clipboard pulls are serialized by a single ingest lock: two fast copies cannot interleave their
OCR/database work or commit out of order. Only files named `<64 hex>.<ext>` are eligible for
orphan cleanup, so a user-saved file in the images directory is never deleted.

OCR actions use the same region overlay but stop at text: OCR → insert a text-only item →
`SetClipboardText`. No image or thumbnail is saved/stored. Screenshots and OCR are deliberately
separate hotkeys/actions.

## Paste flow

1. Extension records the focused `Meta.Window` before `ShowHistory`.
2. User presses Enter on an item; app hides the window.
3. App calls extension `Paste(text)`.
4. Extension sets the clipboard through `Meta.SelectionSourceMemory`/`St.Clipboard`.
5. Extension activates the recorded window and waits until focus is no longer clipshot.
6. Extension injects the configured shortcut via
   `Clutter.VirtualInputDevice` (a D-Bus-triggered paste has no current event, so the code uses
   `GLib.get_monotonic_time()`, which is the microsecond epoch Clutter expects).

Shift+Insert is the default: the nested key-catcher test proved it works, while Ctrl+V via
keyvals did not. Ctrl+V now uses keycodes (29/47) and remains selectable in the schema.

## Search

- `search::fts_query` quotes every token and appends `*`; operators cannot leak through.
- Empty query → recent items ordered by pinned, then `ts DESC`.
- FTS → `bm25(items_fts)` ascending.
- Query embedding → cosine over every valid stored vector (all scores are collected, then
  sorted) → RRF with `k = 60` → top `limit`.
- When search descriptions are enabled, two more ranked lists join the fusion: caption FTS
  (`bm25(captions_fts)`) and caption vectors (text embeddings of the generated phrase). Both
  use weight `0.5`; OCR FTS and item vectors keep weight `1.0`. With descriptions disabled or
  cleared the result is exactly the original two-list fusion.
- Text embeddings are multilingual: EmbeddingGemma-2 supports 100+ languages, with uneven
  quality by language. The fixed `title: ...` / `task: search result | query: ...` prefixes are
  English instructions and do not restrict the content language. FTS5 uses `unicode61`, which is
  language-agnostic but does not stem or segment scripts specially. Caption prompts explicitly
  ask for English, so caption keyword matches favor English while semantic matching can still
  cross languages.
- Screenshot rows embed the image itself through the pinned EmbeddingGemma-2 projector; if the
  projector is missing or incompatible, they fall back to OCR-text vectors. Captions never
  replace OCR text or these vectors.
- FTS results are shown immediately; semantic results update when the embedder answers.
- If the embedder is absent or cannot start, search remains FTS-only. Never refuse to start.

## Clipboard manager UI

One `AdwApplicationWindow` contains one `AdwNavigationView`. The main page holds the header bar
(pause and menu), search entry, filter chips, history list and footer. A preview is pushed as a
second navigation page, so there is no second window and no dialog stacking.

- The list is a `GtkListBox` in `SelectionMode::Multiple`. Text rows show a two-line preview and
  a type icon; image rows show a 104×68 thumbnail and a truncated OCR preview (five lines maximum,
  or `[image]` when no text was recognized). More Info shows the full OCR text for images. The
  outward `Search` method still returns `[image]`, never OCR text. Described images add a
  `Described` check badge. Ctrl+click toggles rows and updates the app's selection anchor;
  Shift+click extends the range from that anchor, not from row 1. Ctrl+A selects all visible
  rows. A selection bar appears for two or more selected rows.
- Filters map to `Db::recent_filtered` / `Db::search_fts_filtered` (`kind = text|image`,
  `pinned = 1`). The same predicate is passed into `search::hybrid_filtered` and applied again
  before rendering.
- Search shows filtered FTS results immediately and starts a spinner. The semantic query is
  debounced for 140 ms, then `request_search` runs the hybrid search off the GTK thread and posts
  `SearchResults`/`SearchFailed` with a generation tag, so typing does not queue one model
  embedding per keystroke and stale answers are dropped.
- Pin, forget, copy and pause use the same `AppHandle` paths as D-Bus. Copy calls
  `SetClipboardText` without restoring focus or pasting. Batch Forget goes through
  `Db::forget_many` in one transaction; Pin/Unpin uses `Db::set_pinned_many`. Refresh keeps all
  selected rows that are still present.
- Toasts are `AdwToast`; empty and error states use `AdwStatusPage`; the header pause control
  and banner share one state.
- Escape clears a multi-selection first, then hides the window on the main page; on a preview
  page it pops back to the list. Up/Down/Enter/Ctrl+P operate on the list; Ctrl+F focuses
  search; Ctrl+A selects all; Delete forgets the selection when the list has focus, Ctrl is
  held, or the search field is empty.
- A text preview shows the full stored text with a Copy action. An image preview reads the
  manager-owned full-resolution file into a `GtkScrolledWindow`/`GtkPicture` canvas with a
  floating toolbar: fit, zoom, pan, Copy, Crop and Save As. The picture is sized to
  `image × zoom`; drag pans the scroll adjustments and the mouse wheel zooms. Crop mode overlays a
  `GtkFixed` selection on the picture, maps display coordinates back to source pixels, and offers
  Copy crop / Save crop. Copy goes through the normal clipboard image path
  (`SetClipboardImageMime` for a non-PNG original, `SetClipboardImage` for PNG/crop fallback), so
  the manager observes it; a full image keeps its original bytes and format (deduping by SHA),
  while a crop is encoded as PNG and becomes a new row. Save As uses `GtkFileDialog` and never
  writes over the manager-owned file. Image rows also carry the **Extract with VLM** menu.
  Previews are pushed one level at a time, so a VLM result returns to the image preview with
  Back. `ShowHistory`/Settings still pop to the list.
- **More Info** is available from every row. `Db::item_details` supplies type, source/time,
  pinned state, ID, SHA-256, path, file size and image dimensions, vector dimensions, the full
  OCR text for images, and—for images—the generated search description with model/prompt version
  and description-vector dimensions. The full OCR text and caption are visible here; rows show
  only a truncated OCR preview. Both have copy buttons. Text rows show character and byte counts.
- Settings is a lazily-built in-window navigation page. It shows database counts/storage and
  llama-server/model status; checks SQLite integrity, foreign keys, vector sizes and managed
  image files; can optimize the database, rebuild FTS, reindex missing/malformed text, image and
  caption vectors, start/restart/stop the embedding child, edit its idle timeout, and record/reset
  the five global hotkeys. The hotkey editor checks for duplicate clipshot bindings and conflicts
  against GNOME Shell, window-manager and media-key schemas, and can restore GNOME's screenshot
  shortcuts. The **Privacy and filtering** group exposes independent switches for excluded apps,
  API keys, PEM blocks, JWTs, password assignments and card numbers, plus an excluded-application
  entry; changes rebuild the live `SecretFilter`. The **Image understanding** group shows the VLM
  model/server, toggles image actions and search descriptions, chooses sparse/all description
  coverage, generates or clears descriptions, and edits the VLM idle timeout. **Clear** also
  turns automatic descriptions off so the worker cannot immediately recreate them; enabling the
  toggle starts a fresh pass. DB checks and maintenance run on `spawn_blocking`; reindex, caption
  generation and server actions run on the Tokio runtime and post progress back to the GTK thread.
- Indexing status is not polled. `Item.embedded` is true only for a valid 256-d vector, and
  `AppHandle` keeps an in-memory `EmbeddingState` for work in flight or failed in this process.
  `embed_item`/`embed_image_item` emit `UiCommand::EmbeddingChanged { id, state }` when a task
  starts and finishes; the row status and footer spinner update in place. Every row shows
  `Indexed`, `Not indexed`, `Index failed`, or `Indexing…` after the source and time, before the
  pinned badge. A restart turns unfinished rows into `Not indexed` instead of leaving a
  permanent spinner. `Item.described` adds the `Described` badge; `CaptionIndexed` reveals the
  badge in place without rebuilding the list.

## Storage

WAL, `synchronous=NORMAL`, `foreign_keys=ON`, file mode `0600`, directory `0700`.

```sql
CREATE TABLE items (
  id INTEGER PRIMARY KEY,
  ts INTEGER NOT NULL,
  source_app TEXT,
  kind TEXT NOT NULL CHECK (kind IN ('text','image')),
  text TEXT,
  thumb BLOB,
  path TEXT,
  sha256 TEXT NOT NULL UNIQUE,
  pinned INTEGER NOT NULL DEFAULT 0
);

CREATE VIRTUAL TABLE items_fts USING fts5(
  text, content='items', content_rowid='id',
  tokenize='unicode61 remove_diacritics 2'
);

CREATE TABLE vectors (
  item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
  vec BLOB NOT NULL
);

CREATE TABLE captions (
  item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
  text TEXT NOT NULL,
  model TEXT NOT NULL,
  prompt_version INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);

CREATE VIRTUAL TABLE captions_fts USING fts5(
  text, content='captions', content_rowid='item_id',
  tokenize='unicode61 remove_diacritics 2'
);

CREATE TABLE caption_vectors (
  item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
  vec BLOB NOT NULL
);
```

Triggers keep `items_fts` in sync on insert/delete/text update. Captions have their own table,
FTS index and vectors; clearing them never touches `items.text` or `vectors`. Dedupe is by
SHA-256: a duplicate copy bumps `ts` and `source_app`, and repairs a missing/old path, OCR text or
thumbnail instead of inserting another row. Managed image files are written through a private
temporary file and renamed; startup and post-ingest cleanup remove only unreferenced
manager-named files (`<64 hex>.<ext>`). `Forget` (single or a multi-selection) deletes the
rows in one transaction, along with the FTS entries, vectors, captions and manager-owned image
copies; FTS triggers and `ON DELETE CASCADE` handle the children. A Pictures file is never
deleted. Batch Copy includes text rows only; image OCR leaves the manager only through the
explicit **Copy text (OCR)** action (rows and More Info may display it).

Text rows live forever. Image rows keep the thumb, the manager-owned path and OCR text used for
search, row previews and More Info. Full images live under
`$XDG_DATA_HOME/clipshot/images` (manager, original format) and `~/Pictures/clipshot`
(user-visible screenshots), never inside SQLite. Unpinned image history is capped at 500 rows /
2 GiB of managed files and pruned oldest-first; pinned rows are exempt. OCR actions create no
image at all.

## Threading and lifecycle

- GTK main thread: window, command channel receiver, clipboard set during paste fallback.
- Tokio runtime: zbus service, ingestion, embeddings, llama supervision.
- DB: `Arc<Db>` with a `Mutex<Connection>`; operations are short and parameterised. Move long
  work off the GTK thread when ingest/OCR grows. Clipboard pulls take a Tokio ingest lock so
  their OCR and writes are serialized.
- Secret filtering lives in `Arc<Mutex<SecretFilter>>`; Settings rebuilds it from the current
  flags/list and swaps it atomically. A poisoned lock fails closed (items are dropped).
- Both model children share one `ManagedServer` lifecycle helper (`infer.rs`): lazy start,
  restart a dead child, health status, guarded idle stop, and explicit shutdown. The embedding
  module adds its request guard; `vlm.rs` adds its one-generation request mutex.
- `llama-server`: one child for embeddings, ephemeral port chosen by binding `127.0.0.1:0`,
  health-checked, and killed on a graceful exit. A SIGTERM can orphan the child; the next
  embedding request starts a fresh server. An idle monitor checks every 30 seconds and stops the
  child after `llama_idle_minutes` without a request (default 10, `0` disables); an active
  request guard prevents stopping mid-embed. The Settings page can also stop/restart it
  manually, and `Quit`/`--backfill` stop it explicitly. There is no failure backoff yet.
- The VLM is a second lazy child with its own health check, short idle timeout (default 3
  minutes), Settings start/stop, and explicit stop on `Quit`/`--backfill`. Requests are
  serialised inside `src/vlm.rs`. Image actions run only from the manager; caption generation
  runs in a background worker and never blocks ingest.
- The app starts hidden under systemd (`--hidden`) and only presents on demand. `clipshot
  --show` (and the desktop entry) activates the resident instance through `ShowHistory`. The
  extension watches `org.clipshot.App` and adds the panel button plus hotkeys only while that
  name is owned; `Quit` or a crash removes them. The extension's `org.clipshot.Shell` service
  stays exported for the next app start, and starting the app re-adds the panel button.
- The GTK application ID, window icon name, desktop file and Wayland WM class are all
  `org.clipshot.App`. `scripts/install.sh` installs `256x256` and `512x512` full-color PNGs,
  the `org.clipshot.App-symbolic.svg` panel glyph, and `org.clipshot.App.desktop` into the
  user's hicolor/applications directories. A full-color scalable `org.clipshot.App.svg` is not
  installed: GNOME prefers it at app-grid sizes, and the old one produced a small clipboard
  inside a dark tile. The installed icon files live in `assets/`.

## Fail-soft matrix

| Missing | Behaviour |
|---|---|
| extension | app runs; history/search still work; no clipboard events, hotkeys, capture or paste |
| OCR models | text clipboard/history/search still work; OCR action is unavailable; images still save/copy/embed but lose keyword text |
| embedder/llama.cpp | FTS-only search; no semantic ranking |
| VLM | image actions hidden; no caption generation; existing captions still searchable; everything else works |
| DB write error | log ID/error; never crash the UI |

## Performance notes

Measured on the target machine, not hard budgets:

| Operation | Measurement |
|---|---|
| OCR, 1024×186 13 px paragraph | ~0.56 s warm |
| OCR, 1280×800 screen / 1232×668 window | ~0.62 s / ~0.42 s in the nested harness |
| Text embed | ~19 ms CPU, ~30 ms Vulkan |
| Image embed | ~3.2 s CPU; ~0.26 s first / ~0.07 s warm on Vulkan |
| VLM search caption, warm | ~0.2–0.4 s |
| VLM read text / code / LaTeX, warm | ~0.3 s / ~1.1 s / ~0.8 s |
| VLM Markdown table, warm | ~1.7 s; dense 12-row table ~3.0 s |
| VLM server start + model load | ~1 s; ~1.2 GB VRAM on the target GPU |
| Screenshot save + clipboard + feedback | local D-Bus and disk; not separately benchmarked |
| Cold start / popup / idle RSS | not formally benchmarked |

The manager debounces the semantic query by 140 ms and caches decoded row thumbnails by item id,
so typing and refreshes do not re-decode every thumbnail or queue an embedding per keystroke.
Clipboard images are decoded once for both the thumbnail and OCR; large PNG copies reuse the
stored bytes instead of re-encoding.

The llama-server child is started lazily on the first embedding request and kept alive until the
configured idle timeout stops it (default 10 minutes, `0` disables). The next embedding request
cold-starts it again. The Settings page can stop/restart it manually. Failure backoff and finer
resource tuning are still planned.

The VLM child is separate and starts lazily on the first image action, Settings start, or
caption request. It loads VisionPsy2-850M plus its mmproj, stops after the VLM idle timeout, and
is stopped explicitly by `Quit`/`--backfill`. See `src/vlm.rs` and ADR-026.

## Deferred

Image actions over multiple selected images, freeform image questions, configurable
hotkeys/retention, annotation/upload, freeform capture, click-to-pick window, repeat-last-region,
delay capture, and OCR tiling for very large images.
