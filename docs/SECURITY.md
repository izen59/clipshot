# Security and privacy

## Threat model

Single user, single machine, GNOME Wayland. The session bus is already per-user; any process
running as the same user can call `org.clipshot.App`. The protection goal is not isolation from
the user's own processes, but:

1. not retaining secrets that were copied by accident or by a password manager;
2. not putting full image bytes into the database (the manager keeps image files on disk and
   the database holds only a thumbnail, path, OCR text and vector);
3. not leaking clipboard or screenshot contents into logs or crash reports;
4. keeping the database private to the user;
5. failing in a way that does not silently widen exposure.

## Filtering layers

### 1. Extension, before data crosses D-Bus

- Reject any clipboard advertising `x-kde-passwordManagerHint`. GNOME Clipboard History uses the
  same check before reading text.
- The extension does not write clipboard contents to logs.

### 2. App, before insert

`src/secrets.rs` applies, in order:

- **Excluded app** (switchable): WM_CLASS contains one of the configured app names (default:
  keepassxc, 1password, bitwarden, seahorse), case-insensitive.
- **Size:** text longer than `max_text_bytes` (default 1 MB) is dropped. This is always on.
- **Image size:** clipboard images larger than `max_image_bytes` (default 32 MiB) are dropped
  before decoding or copying. This is always on.
- **Built-in patterns** (switchable independently): API keys, PEM blocks, JWTs, generic
  secret/password assignments.
- **Custom patterns:** any additional regexes in `patterns` are always applied.
- **Card numbers** (switchable): 13–19 digit runs validated with Luhn.

The built-in pattern switches and the excluded-application list are in **Settings → Privacy and
filtering**; the same fields live in `${XDG_CONFIG_HOME}/clipshot/config.json`. Invalid custom
regexes are a startup/Settings error, not a silent skip. The Settings page writes runtime fields
(`llama_idle_minutes`, the VLM switches/timeouts, and privacy filters) through a private
temporary file renamed into place (`0600`). The file never contains clipboard content. Self-write
detection stores only a SHA-256 of the text clipshot just wrote, never the text itself.

This is best-effort. Pattern misses are possible; the product must never claim it catches all
secrets.

## What is stored

- Text entries: the text, source app, timestamp, SHA-256.
- Image entries: a downscaled thumbnail (WebP), manager-owned full-resolution path, OCR text,
  source app, timestamp, SHA-256. The OCR text is stored in SQLite and used for search, shown as a
  truncated preview in image rows, shown in full on **More Info**, and copyable through **Copy
  text (OCR)**. It is not written to the journal or application log output. Full image bytes are
  **not** stored in SQLite; the full-resolution file lives at the manager-owned path below.
- The manager writes an independent, byte-for-byte copy to
  `$XDG_DATA_HOME/clipshot/images/<sha256>.<ext>` (file `0600`, directory `0700`), preserving the
  original format. Writes use a private temporary file, fsync and rename; startup and post-ingest
  cleanup delete only unreferenced files with clipshot's `<64 hex>.<ext>` name, never a user-saved
  file. It never hardlinks: deleting or moving a `~/Pictures/clipshot` screenshot leaves the
  manager copy intact, and vice versa. Other applications' copied images are written only to app
  data.
- Screenshot actions save the user-visible PNG to `$XDG_PICTURES_DIR/clipshot` (file `0600`).
  OCR-only actions never save an image.
- Unpinned image history is capped at 500 rows / 2 GiB and pruned oldest-first. `Forget` deletes
  the manager copy and the database row; it never deletes a Pictures file.
- Audio is not used; the app disables the mmproj audio encoder so it is not loaded.
- Vectors: 256 little-endian f32 values per item. Image vectors are image embeddings from
  the pinned EmbeddingGemma-2 projector; if it is absent, the stored OCR text is embedded
  instead. OCR text is read from SQLite for these operations; it is not written to log output.

## At rest

- Data dir `~/.local/share/clipshot` is created `0700`.
- Database file `clip.db` is set `0600`; WAL/SHM inherit the directory permissions.
- Config dir `~/.config/clipshot` is `0700`; the default config is installed `0600`.
- The DB is not encrypted. Full-disk encryption is the OS-level control. Do not add a custom
  cipher without an explicit product decision.

## Logging

Storing data in SQLite, FTS or vectors is not logging. `Search` reads OCR text from SQLite; it
does not print it. The rules below apply to stderr, journald and application log files.

Allowed: item IDs, counts, byte sizes, file paths, model/runtime status, D-Bus method names,
timings, source app *names* (not contents), error messages that do not embed clipboard text.

Forbidden: the text of a copied/OCR'd item, image bytes, query text that could be a secret,
full D-Bus payloads, model contents.

`dbus.rs` logs method names, item IDs, byte counts and drop reasons; none of those contain
clipboard text. Keep it that way.

## Forget and deletion

`Forget` on one item or a multi-selection removes in one database transaction:

- `items` row;
- `items_fts` entry (trigger);
- `vectors` row (`ON DELETE CASCADE`).

After the commit it removes the manager-owned image file if the stored path is under
`$XDG_DATA_HOME/clipshot/images`. It never deletes a `~/Pictures/clipshot` file. File removal is
best-effort; a failed unlink records the error only.

Batch Copy writes only the selected text rows to the clipboard, joined with newlines. Image
rows contribute nothing, so batch copy never includes image OCR. OCR leaves the manager only
through the explicit **Copy text (OCR)** action or the More Info copy button.

There is no soft-delete and no trash. The database operation is immediate. Verify with
`docs/VERIFY.md`.

## Settings actions

- Integrity checks run `PRAGMA quick_check`, `PRAGMA foreign_key_check` and vector-length
  checks. They only read metadata; item text and image bytes are not written to logs.
- Optimize/VACUUM and FTS rebuild operate on the manager database. Reindex reads the
  manager-owned image file (or falls back to OCR text) to recover an item vector; caption
  vectors are rebuilt from their stored description text. Failures log the item ID and error only.
- Reindex never writes to `~/Pictures/clipshot`; it only reads the manager copy under
  `$XDG_DATA_HOME/clipshot/images`.
- Start/restart/stop controls the loopback `llama-server` child. No settings action exposes a
  remote network listener or arbitrary command execution.
- Auto-sleep only stops that child after the configured quiet period; it does not stop the
  manager or touch history. Saving the timeout rewrites `config.json` atomically (`0600`).

## Hotkeys

- The app stores hotkeys only in the extension's GSettings schema; the shortcut recorder does not
  write clipboard content to logs or configuration.
- `PauseHotkeys` temporarily disables clipshot's global bindings while a shortcut is recorded;
  it is re-enabled on save, cancel, page close, or window close.
- Conflict warnings read only GNOME's keybinding schemas (Shell, WM, media keys). They cannot
  enumerate arbitrary third-party application shortcuts.
- **Restore GNOME screenshot shortcuts** resets the three GNOME keys and clears clipshot's
  conflicting screenshot hotkeys; it does not touch history or files.

## D-Bus exposure

- Both services are on the session bus, same user. There is no authentication because the bus
  is already per-user.
- `Search` returns stored text for text rows and `[image]` for image rows. Any same-user process
  could read text history; this is inherent to a user-level clipboard manager. Image OCR is never
  returned by `Search`; it can be visible in the manager UI but is not part of the outward result.
- The desktop entry runs `clipshot --show`. With a resident app it only calls `ShowHistory` and
  exits; without one it starts the normal app with the window visible.
- The extension is trusted code running in gnome-shell. Do not let the app send arbitrary
  shell commands or file paths to it beyond the documented clipboard/capture/paste methods.
- Never expose a method that deletes arbitrary files or writes arbitrary paths from the app.

## Capture privacy

- Screenshot capture returns raw PNG bytes. The extension writes the capture to a short-lived
  `$XDG_RUNTIME_DIR` file (because `Shell.Screenshot` did not reliably fill a memory stream) and
  deletes it in a `finally` block. The app writes the user-requested file under
  `$XDG_PICTURES_DIR/clipshot` with `0600` and copies the image to the clipboard.
- The portal fallback is not implemented. If it is added later, read the returned file URI,
  delete it (`Gio.File::delete`) and do not leave extra portal files in `~/Pictures`.
- The screenshot feedback preview receives the same PNG bytes over D-Bus, decodes them in the
  shell and drops the actor after ~2.4 s. It writes no file and does not write content to logs.
- At runtime clipshot contacts only the loopback llama-server; there is no upload path or remote
  endpoint. Model and llama.cpp downloads happen only when the fetch scripts are run.
- `reqwest` is built without TLS, so the app has no HTTPS client.

## Model and binary supply chain

- Model files are pinned by SHA-256 in `scripts/fetch-models.sh`; the script refuses a mismatch.
- llama.cpp is a pinned GitHub release with a pinned SHA-256 in `scripts/fetch-llama.sh`.
- Models are not committed and are excluded by `.gitignore`.
- Licenses: PP-OCRv6 and EmbeddingGemma-2 Apache-2.0; VisionPsy2 Apache-2.0; llama.cpp MIT.
  The project's own license is intentionally undecided.

## VLM

- The VLM probe is a manual developer tool; it may print fixture output to the terminal.
- The resident app must not write VLM prompts, captions or action results to logs; log IDs,
  timings and error classes only.
- Captions are local search metadata: never displayed on image rows and never returned by Search.
  They are shown only in the user-initiated **More Info** page, never sent to a remote service,
  and removed by clearing the feature. Clearing invalidates in-flight generation, deletes caption
  vectors with their caption, and turns automatic descriptions off so they cannot immediately
  return. OCR text is visible only in the manager rows/More Info and is not written to log output.
  Action results are shown only in the user-initiated preview and copied only on request.
- The VLM child only talks to `127.0.0.1`; it adds no internet egress.

## Image preview

- Copy image uses the normal extension clipboard path; a full image keeps its original
  bytes/format (so it dedupes by SHA) and a crop is encoded as PNG (creating a new image row).
  Clipboard bytes are not written to log output.
- Save As writes only to the user-selected path and refuses the manager-owned image path; it does
  not modify history or the managed copy.
- Crop/save encoding runs off the GTK thread and reports errors without logging image bytes or OCR
  text.

## Failure modes

- Missing models → OCR/semantic features disabled; text history still works.
- Missing llama-server → FTS-only; no crash.
- Missing VLM model → image actions hidden; captions stop; OCR/vector search unaffected.
- Caption generation failure → that image is skipped for the run; no OCR, item vector or row is
  changed. Clearing descriptions removes only caption data.
- Database write failure → log IDs/error class; do not write contents to logs; do not corrupt the DB.
- Extension absent → app still runs, history/search work, but there are no clipboard events,
  hotkeys, capture or paste. Capture does not currently fall back to the portal.
- App absent → extension logs/ignores; clipboard changes are not buffered indefinitely.

## Out of scope

- Encryption of the database.
- Cross-user or network sync.
- Cloud OCR/embeddings.
- Hiding history from other same-user processes.
