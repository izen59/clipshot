# clipshot

clipshot is a clipboard manager for GNOME on Wayland. It records text and images, indexes them
for full-text and local semantic search, and adds screenshot and OCR tools to the same resident
app. Everything stays on the machine.

It is built as a native Rust service with one GTK/libadwaita window and a small GNOME Shell
extension for the capabilities Wayland reserves for the shell: clipboard access, global hotkeys,
the region selector, and paste injection.

## Features

- **Clipboard history** for text and raster images (PNG, JPEG, WebP, BMP), with deduplication,
  pinning, search, multi-select, batch copy/pin/forget, and a pause switch.
- **Hybrid search** over full-text and local embeddings. Results update as you type, with
  All/Text/Images/Pinned filters.
- **Image-aware history**: thumbnails, a full-resolution in-window preview with zoom/pan,
  copy, crop and Save As, and an explicit **Copy text (OCR)** action.
- **Screenshots** of a region, the active window, or the active monitor. They save a PNG to
  `~/Pictures/clipshot`, play the system capture sound, and show a short preview.
- **OCR** for screenshots and copied images, and an **OCR region** tool that copies text without
  saving an image.
- **Optional local image understanding** with VisionPsy2: Markdown, code, LaTeX, JSON, read-text
  and describe actions, plus opt-in search descriptions for images.
- **More Info** for every item: source, time, hash, storage path, image size, vector dimensions,
  the recognized OCR text, and the search description when one exists.
- **Settings and maintenance**: database health checks, VACUUM/optimize, FTS rebuild, embedding
  reindex, llama-server controls and idle timeouts, a hotkey editor, and an independent privacy
  filter editor.
- **Local-only and private by default**: configurable secret filtering and no runtime internet
  access.

## Requirements

- GNOME Shell 50 on Wayland. clipshot is developed and tested on Ubuntu 26.04.
- Rust stable, `pkg-config`, and the GTK4/libadwaita development packages to build.
- `libonnxruntime1.23` for OCR.
- Vulkan and a GPU driver for fast embeddings. Without a usable GPU the bundled llama.cpp build
  falls back to CPU.

X11, other desktop environments, and tray/StatusNotifier integrations are not supported. The
GNOME extension is required for clipboard events, capture and paste.

## Install

### 1. Dependencies

```bash
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev \
  libonnxruntime1.23 libvulkan1 curl sqlite3
```

### 2. Models and llama.cpp

```bash
# OCR + text/image embeddings (~855 MiB)
./scripts/fetch-models.sh

# llama.cpp b12994 Vulkan build
./scripts/fetch-llama.sh

# Optional: VisionPsy2 image actions and search descriptions (~692 MB)
./scripts/fetch-models.sh --vlm
```

Model files are pinned by SHA-256 and are not stored in the repository. See
[`models/README.md`](models/README.md) for files, sizes and hashes.

### 3. Install the app

```bash
./scripts/install.sh
```

The installer builds the release binary, installs the desktop entry, icons, GNOME extension and
systemd user service, and starts the service. It also copies a default configuration if none
exists. The binary is installed to `~/.local/bin`; make sure that directory is on your `PATH`.

On Wayland, GNOME only discovers a newly installed extension at session start. **Log out and back
in once after the first install.** Later app-only updates are picked up by restarting the service;
extension changes also need one logout/login.

Verify the installation:

```bash
clipshot --doctor
gnome-extensions info clipshot@izen.local
systemctl --user status clipshot
journalctl --user -u clipshot -n 50 --no-pager
```

## Usage

| Action | Default shortcut |
|---|---|
| Open clipboard manager | `Super+Shift+V` |
| Screenshot region | `Print` |
| Screenshot active window | `Shift+Print` |
| Screenshot active monitor | `Alt+Print` |
| OCR region | `Super+Shift+T` |

clipshot's default screenshot keys overlap with GNOME's built-in screenshot bindings. On a fresh
session, free those GNOME bindings once (the commands are in
[`docs/PLATFORM.md`](docs/PLATFORM.md#global-hotkeys)) or assign different clipshot keys in
Settings. The Settings action **Restore GNOME screenshot shortcuts** puts GNOME's bindings back
and clears clipshot's conflicting screenshot keys.

### Clipboard manager

`Super+Shift+V` opens the manager with the search field focused.

- **Search** runs full-text and semantic matching over text and image contents. Image rows show a
  truncated OCR preview when text was recognized, or `[image]` when it was not.
- **Language:** semantic search uses EmbeddingGemma-2, which supports 100+ languages, though
  quality varies by language. The fixed English task prefixes are instructions, not a restriction
  on the content language. FTS is Unicode-aware but does not stem or segment languages specially.
  OCR quality depends on PP-OCRv6's script coverage; generated search descriptions are in English.
- **Filters** switch between All, Text, Images and Pinned.
- **Keyboard:** Up/Down move, Enter pastes text or opens an image preview, Ctrl+P pins, Ctrl+F
  focuses search, Ctrl+A selects all, Ctrl+, opens Settings, and Delete forgets the selection.
- **Multi-select** with Ctrl/Shift+click or Ctrl+A; the selection bar offers copy for text rows,
  pin/unpin and forget.
- **Row menu (⋮ or right-click):** paste, copy, preview, More Info, pin/forget, Copy text (OCR)
  for images, and optional VLM actions.
- **More Info** shows the full OCR text for images, with a copy button, alongside the generated
  search description when one exists.
- **Pause** stops recording and shows a Resume banner.

### Screenshots and OCR

Screenshot actions save a PNG to `$XDG_PICTURES_DIR/clipshot` (default `~/Pictures/clipshot`) and
put it on the clipboard. The clipboard manager then creates the history row. In the region
selector, right-clicking during a drag discards that rectangle and lets you draw again; Escape
cancels. An open top-bar menu (quick settings, notifications or the clipshot menu) is left open
for every capture action and for the manager. Region, window and monitor screenshots can therefore
include it, and OCR can read it. The manager may stay behind the menu until the menu is dismissed.


OCR region copies the recognized text and creates a text-only history entry. It never saves an
image. A short confirmation sound plays only once the text has been recognized, stored and put on
the clipboard.

### Images

The manager keeps its own independent, byte-for-byte copy of every copied image under
`$XDG_DATA_HOME/clipshot/images`, preserving the original format. Screenshots therefore exist
twice: once in Pictures and once in the manager. `Forget` removes only the manager copy. Unpinned
image history is capped at 500 entries or 2 GiB and pruned oldest-first; pinned images are exempt.

The image preview supports fit/1:1, mouse-wheel zoom, drag panning, copy, crop, and Save As. A
full-image copy keeps the original format and dedupes the history row; a crop is saved as PNG and
becomes a new row.

### Search descriptions and image actions

When the optional VLM is installed, image rows and the image preview offer **Extract with VLM**:
copy as Markdown, code, LaTeX or JSON, read text, or describe the image. Results open in a
read-only preview and are never written to history automatically.

**Search descriptions** are opt-in. In sparse mode, only images with little or no OCR text are
described. Descriptions add lower-weight keyword and semantic search signals; they never replace
OCR text or image vectors and can be removed with **Clear**. Clear also switches descriptions off
so they are not immediately regenerated; enable the toggle again to rebuild them.

## Configuration

| Path | Purpose |
|---|---|
| `${XDG_CONFIG_HOME:-$HOME/.config}/clipshot/config.json` | Secret filters, size limits, idle timeouts and VLM toggles |
| `${XDG_DATA_HOME:-$HOME/.local/share}/clipshot/clip.db` | SQLite history, FTS and vectors |
| `${XDG_DATA_HOME:-$HOME/.local/share}/clipshot/images` | Manager-owned image copies |
| `${XDG_PICTURES_DIR:-$HOME/Pictures}/clipshot` | User-visible screenshots |
| `${XDG_DATA_HOME:-$HOME/.local/share}/clipshot/models` | OCR, embedding and optional VLM models |

`config.json` supports the independent privacy-filter switches, the excluded-app list, custom
secret-detection regexes (always applied), text/image size limits, llama-server idle timeouts and
the VLM switches. The privacy fields are also editable in Settings; hotkeys are edited in Settings
and stored in the GNOME extension schema, not in `config.json`.

Environment overrides:

- `CLIPSHOT_MODEL_DIR` — alternate model directory.
- `CLIPSHOT_LLAMA_SERVER` — alternate `llama-server` binary.

### Command line

```bash
clipshot --show       # present the window, starting the app if needed
clipshot --doctor     # print platform, model and runtime status
clipshot --backfill   # embed missing vectors and generate enabled descriptions
clipshot --hidden     # start the resident service without a window
clipshot --version
```

## Privacy and security

- Secret filtering is configurable in **Settings → Privacy and filtering**. Excluded
  applications (comma-separated WM class substrings), API keys, PEM private-key blocks, JWTs,
  password-style assignments and card numbers can each be enabled independently. Text/image size
  limits always apply. Additional custom regexes can be added to `config.json`.
- Image OCR is used for keyword and semantic search, shown as a truncated preview (at most five
  lines) in image rows, and shown in full on **More Info** with a copy action. The outward D-Bus
  `Search` method still returns `[image]` for image rows.
- **Everything is local at runtime.** History, manager-owned images, OCR text and captions are
  stored on this machine; search queries are processed locally using local model files. The only
  runtime network call is to the local llama-server on `127.0.0.1`; clipshot does not send data
  over the internet. There is no telemetry, cloud service, account or upload.
- The full-resolution image is saved as a manager-owned file under `images/` (`0600`, directory
  `0700`). The database stores only a thumbnail, managed path, OCR text, vectors and metadata,
  never the full image bytes. Both the database and the image files are private to the user.

See [`docs/SECURITY.md`](docs/SECURITY.md) for the full threat model and failure modes.

## How it works

GNOME Wayland does not let normal applications read another app's clipboard, register global
hotkeys, draw a full-screen selector, or synthesize paste. Those operations are handled by the
GNOME Shell extension. The resident Rust process owns storage, search, OCR, embeddings, model
supervision and the GTK window. The two communicate over D-Bus.

```text
GNOME Shell 50 + clipshot extension
        │ D-Bus
        ▼
clipshot (Rust, resident)
  ├─ SQLite + FTS5 + embeddings
  ├─ PP-OCRv6 (in-process ONNX)
  └─ llama-server (embeddings, optional VLM)
```

See [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for the process model, D-Bus contracts,
data flow and schema.

## Documentation

- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) — process model, D-Bus contracts, flows, schema.
- [`docs/DECISIONS.md`](docs/DECISIONS.md) — design decisions and trade-offs.
- [`docs/PLATFORM.md`](docs/PLATFORM.md) — GNOME 50/Wayland behavior and implementation notes.
- [`docs/VERIFY.md`](docs/VERIFY.md) — build, test and manual verification instructions; its
  [troubleshooting table](docs/VERIFY.md#11-troubleshooting) covers common install/runtime issues.
- [`docs/SECURITY.md`](docs/SECURITY.md) — secrets, permissions and privacy.
- [`models/README.md`](models/README.md) — model files, sizes, hashes and provenance.
- [`assets/README.md`](assets/README.md) — installed icon variants.
- [`AGENTS.md`](AGENTS.md) — repository rules and development workflow.

Development and testing workflows are documented in
[`docs/VERIFY.md`](docs/VERIFY.md) and [`docs/PLATFORM.md`](docs/PLATFORM.md); contribution and
repository rules are in [`AGENTS.md`](AGENTS.md).

## License

No license has been selected yet.
