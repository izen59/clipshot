# Architecture

## Goal

One resident program that records clipboard text/images forever in SQLite, searches them
with FTS5 plus 256-d embeddings, captures screen regions/windows/screens on hotkeys, OCRs them,
and puts the text back on the clipboard.

The GNOME extension and the Rust process are **one product split across a mandatory trust
boundary**, not a frontend/backend pair.

## Process model

| Component | Process | Owns |
|---|---|---|
| GNOME Shell + extension | inside gnome-shell (already running) | clipboard access, global hotkeys, panel, selection overlay, screenshot capture, paste injection |
| `clipshot` | one resident process | SQLite/FTS/vectors, search, OCR, embeddings, GTK window, llama supervision |
| `llama-server` | optional child | embeddings (S4); VLM later |

The app is started by a `systemd --user` unit with `Restart=on-failure`. It is not
D-Bus-activated; `zbus` owns `org.clipshot.App` and a second instance exits.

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
| `Search` | `(su) -> a(ssd)` | id, text, score |
| `Pause` / `Resume` | `()` | stop/start recording |
| `Pinned` | `(sb)` | pin/unpin |
| `Forget` | `(s)` | delete row + FTS + vector |
| `Quit` | `()` | stop the resident process |
| `NotifyClipboardChanged` | `(s)` | extension tells the app to pull |
| `Paused` | property `b` | current recording state |

S0 implements all of these with stubs where the pipeline is not built yet. `Search` already
works against the DB (FTS only until S4).

### `org.clipshot.Shell` — `/org/clipshot/Shell` (planned S1/S3)

| Member | Signature | Purpose |
|---|---|---|
| `CaptureRegion` | `-> ay` | PNG bytes after drag selection |
| `CaptureWindow` | `-> ay` | PNG bytes of focused window |
| `CaptureScreen` | `-> ay` | PNG bytes of whole desktop |
| `CaptureMonitor` | `-> ay` | PNG bytes of active monitor |
| `GetClipboardFormats` | `-> as` | MIME types currently on the clipboard |
| `GetClipboardData` | `(s) -> ay` | raw bytes for one MIME type |
| `SetClipboardText` | `(s)` | set text via the shell's clipboard |
| `SetClipboardImage` | `(ay)` | set image/png via the shell's clipboard |
| `ScreenshotFeedback` | `(ay)` | play the shutter sound and show the temporary preview |
| `Paste` | `(s)` | set text, restore target focus, inject paste |

The app **pulls** data; the extension never pushes blobs unasked. This mirrors the mature
CopyQ approach and supports images without temp files.

## Clipboard flow (S1)

```
Meta.Selection owner-changed
  -> extension caches source_app = focus_window.get_wm_class()
  -> extension calls app.NotifyClipboardChanged(source_app)
  -> app calls GetClipboardFormats()
  -> reject if x-kde-passwordManagerHint is present
  -> prefer non-empty text/plain; else request the first image/* (png preferred)
  -> app hashes bytes; insert/dedupe in SQLite
  -> FTS trigger indexes text immediately
  -> enqueue embedding (S4)
```

No polling. Wayland creates a new selection source per copy, so repeated copies from the same
app still emit `owner-changed`. A refresh when the popup opens covers XWayland/same-source
edges.

Self-copy suppression:

- the extension skips notifying while it is setting the clipboard (paste/OCR result);
- the app ignores a pulled value equal to the text/hash it just wrote, with a short expiry,
  so a fast genuine user copy is not lost.

Text is preferred when both text and an image are offered (e.g. a spreadsheet cell range);
screenshots advertise only `image/png`.

## Capture flow (S3)

Modes map to `Shell.Screenshot` GObject methods:

| Mode | Call |
|---|---|
| Region | own St overlay (physical stage coords) → `screenshot_area(x,y,w,h,stream)` |
| Window | `screenshot_window(include_frame, include_cursor, stream)` |
| Screen | `screenshot(include_cursor, stream)` |
| Monitor | `get_current_monitor()`/`get_monitor_geometry()` → `screenshot_area(...)` |

The extension writes PNG into a `Gio.MemoryOutputStream` and returns `ay`. No file in
`~/Pictures`, no `$XDG_RUNTIME_DIR` file for this path.

Hide the popup/menu first; wait ~100 ms so shell menus are not in the pixels. For window
capture, use the previously focused window if clipshot's own window is focused.

If the extension is unavailable:

- region → XDG portal `Screenshot` with `interactive: true`;
- screen → portal non-interactive (full desktop);
- window/monitor → report an error; the portal cannot faithfully reproduce them.

The portal fallback must pass parent window `wayland:` (GNOME >= 46 rejects an empty string),
subscribe to `org.freedesktop.portal.Request.Response` before calling, use a unique
`handle_token`, time out after 15 s, load the returned URI, then delete the portal file.

Screenshot tool (region/window/screen/monitor):
capture PNG → save it to `$XDG_PICTURES_DIR/clipshot` (`0600`) → copy `image/png` through
`SetClipboardImage` → `ScreenshotFeedback(bytes)` plays the `screen-capture` sound and shows a
small preview at the bottom-right for ~2.4 s. **No database, OCR or embedding work happens
here.** The extension must not suppress `owner-changed` for this copy.

Clipboard manager:
`owner-changed` → `NotifyClipboardChanged` → `GetClipboardFormats`/`GetClipboardData` → text or
image. Images win over text representations. For an image:

1. SHA-256 over the exact clipboard bytes, dedupe;
2. sniff the real format and write an independent copy to
   `$XDG_DATA_HOME/clipshot/images/<sha256>.<ext>` (`0600`), preserving the original bytes and
   extension. No hardlinks: the manager copy and `~/Pictures/clipshot` are fully independent;
3. downscale a WebP thumbnail;
4. OCR for FTS only (`Item::display_text` renders image rows as `[image]`);
5. insert the row (thumb, managed path, OCR text, source, hash);
6. embed the image (OCR text is the vector fallback), prune old unpinned images, refresh the UI.

OCR actions use the same region overlay but stop at text: OCR → insert a text-only item →
`SetClipboardText`. No image or thumbnail is saved/stored. Screenshots and OCR are deliberately
separate hotkeys/actions.

## Paste flow (S2)

1. Extension records the focused `Meta.Window` before `ShowHistory`.
2. User presses Enter on an item; app hides the window.
3. App calls extension `Paste(text)`.
4. Extension sets the clipboard through `Meta.SelectionSourceMemory`/`St.Clipboard`.
5. Extension activates the recorded window and waits until focus is no longer clipshot.
6. Extension injects the configured shortcut via
   `Clutter.VirtualInputDevice` (timestamp `Clutter.get_current_event_time() * 1000`).

Shift+Insert is the default: the nested key-catcher test proved it works, while Ctrl+V via
keyvals did not. Ctrl+V now uses keycodes (29/47) and remains selectable in the schema.

## Search (S2 FTS, S4 hybrid)

- `search::fts_query` quotes every token and appends `*`; operators cannot leak through.
- Empty query → recent items ordered by pinned, then `ts DESC`.
- FTS → `bm25(items_fts)` ascending.
- S4: query embedding → cosine over all vectors (streamed, not loaded into one big buffer) →
  RRF with `k = 60` → top 50.
- Screenshot rows embed the image itself through the pinned EmbeddingGemma-2 projector; if the
  projector is missing or incompatible, they fall back to OCR-text vectors.
- FTS results are shown immediately; semantic results update when the embedder answers.
- If the embedder is absent or dies, search remains FTS-only. Never refuse to start.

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
```

Triggers keep `items_fts` in sync on insert/delete/text update. Dedupe is by SHA-256: a
duplicate copy bumps `ts`, `source_app` and repairs a missing/old `path` instead of inserting.
`Forget` deletes the row, the FTS entry, the vector and the manager-owned image copy; FTS
triggers and `ON DELETE CASCADE` handle the children. A Pictures file is never deleted.

Text rows live forever. Image rows keep the thumb, the manager-owned path and OCR text that is
used only for search; the manager never displays it. Full images live under
`$XDG_DATA_HOME/clipshot/images` (manager, original format) and `~/Pictures/clipshot`
(user-visible screenshots), never inside SQLite. Unpinned image history is capped at 500 rows / 2 GiB of managed files and
pruned oldest-first; pinned rows are exempt. OCR actions create no image at all.

## Threading and lifecycle

- GTK main thread: window, command channel receiver, clipboard set during paste fallback.
- Tokio runtime: zbus service, ingestion, embeddings, llama supervision.
- DB: `Arc<Db>` with a `Mutex<Connection>`; operations are short and parameterised. Move long
  work off the GTK thread when ingest/OCR grows.
- `llama-server`: one child for embeddings, ephemeral port chosen by binding `127.0.0.1:0`,
  health-checked, restarted with backoff, reaped on exit. VLM is a second, lazy child later.
- The app starts hidden under systemd (`--hidden`) and only presents on demand.

## Fail-soft matrix

| Missing | Behaviour |
|---|---|
| extension | app runs; history window works; capture via portal where possible; no clipboard/hotkeys |
| OCR models | text clipboard/history/search still work; OCR action is unavailable; images still save/copy/embed but lose keyword text |
| embedder/llama.cpp | FTS-only search; no semantic ranking |
| VLM | table action absent; everything else works |
| DB write error | log ID/error; never crash the UI |

## Performance budgets

| Operation | Target | Notes |
|---|---|---|
| Popup after hotkey | < 50 ms | measured at `present()`; M2 gate |
| Text copy → searchable | < 100 ms | owner-changed removes the polling floor |
| OCR 800×600 | < 500 ms | measured: det 76 ms @800, rec ~15–25 ms/line |
| Embed one entry | < 80 ms | local llama-server |
| Cold start | < 300 ms | lazy OCR/embedder; window pre-created |
| Idle RSS | < 80 MB | excludes llama children; validate after OCR loads |

## Deferred

VLM table→markdown (850M + mmproj), annotation/upload, freeform capture, click-to-pick window,
repeat-last-region, delay capture, and OCR tiling for very large full-screen captures.
