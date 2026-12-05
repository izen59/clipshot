# clipshot

GNOME-only clipboard history with OCR capture and hybrid search. One resident Rust process plus a thin GNOME Shell extension.

> **Status: v1 feature-complete.** The app has three separate tools sharing one process: a screenshot tool, an OCR tool, and a clipboard manager. Screenshots only save a PNG to `~/Pictures/clipshot` and copy it to the clipboard; the clipboard manager observes that copy and creates the history row. Clipboard text is ingested after secret filtering, and supported raster images (PNG/JPEG/WebP/BMP) are ingested. The manager keeps its own independent, byte-for-byte copy of each image under `$XDG_DATA_HOME/clipshot/images`, preserving the original format. Image OCR is stored for search and an explicit copy action, but is never shown in the list. Text and images are embedded with EmbeddingGemma-2; search is hybrid FTS/vector; pin/forget/pause and paste injection are in place. The clipboard manager window has hybrid search, kind/pinned filters, row actions, Ctrl/Shift multi-select with batch copy/pin/forget, text and image previews, a pause banner, a Settings page with database health/maintenance, embedding-server controls and hotkey editing, empty states, per-item embedding/described status and a database-backed More Info page. The nested harness verifies capture, clipboard ingestion and search; the manager, settings, retry and icon checks were exercised in the nested shell. The optional VisionPsy2 VLM adds image actions (Markdown, code, LaTeX, JSON, read text, description) and opt-in search descriptions. Work after v1: the formal four-app paste matrix.

## Why both a Rust app and an extension?

GNOME Wayland forbids normal applications from reading another app's clipboard, grabbing global hotkeys, drawing a desktop selection overlay, or synthesizing paste. Only the shell can do those. The shell cannot run SQLite, ONNX OCR or llama.cpp efficiently. So:

- **`clipshot` (Rust)** is the program: storage, search, OCR, embeddings, one GTK window.
- **`extension/` (GJS)** is the hands: clipboard events, hotkeys, panel, capture, paste.

They speak over D-Bus. The product has no webview, Python runtime, Electron, or second UI process. (The development harness uses Python only for test fixtures and the preview pixel check.)

```
GNOME Shell 50
  extension.js ── D-Bus ──► clipshot (Rust, resident)
                              ├─ SQLite + FTS5 + vectors
                              ├─ PP-OCRv6 (in-process)
                              └─ llama-server (embedder, optional child)
```

## Requirements

- Ubuntu with GNOME Shell on Wayland (developed on Ubuntu 26.04, GNOME 50.1).
- Rust stable.
- `libgtk-4-dev`, `libadwaita-1-dev`, `pkg-config`, `build-essential`.
- `libonnxruntime1.23` (runtime only; `ort` loads it dynamically).
- `libvulkan1` and a GPU driver for GPU embeddings; without them the Vulkan llama build falls back to CPU.
- `sqlite3` CLI is optional, for manual verification.

```bash
sudo apt install libgtk-4-dev libadwaita-1-dev libvulkan1 sqlite3
```

## Build and test

The core library builds and tests **without GTK**:

```bash
cargo fmt --all -- --check
cargo check --lib --no-default-features
cargo test --lib --no-default-features
cargo clippy --lib --no-default-features -- -D warnings
```

The GUI needs the dev packages:

```bash
cargo build --release --features gui
cargo clippy --all-targets --features gui -- -D warnings
```

## Extension development without logging out

Ubuntu 26.04 does not ship `/usr/libexec/mutter-devkit`, so the gjs.guide
`gnome-shell --devkit --wayland` window cannot start here. Use the headless nested harness:

```bash
./scripts/dev-nested.sh
```

It starts a private D-Bus session and a headless GNOME Shell on a virtual monitor, installs
the current extension into your normal extension directory, starts `clipshot` with temporary
data/config/pictures (real models), runs screenshot capture, clipboard ingestion, a generic
JPEG copy, image embedding, the feedback preview and semantic search, and prints PASS/FAIL with
artifacts. It verifies saved PNGs, standalone manager-owned copies, image clipboard, image
vectors, screenshot OCR searchability, the visible preview, pin/forget/pause and vector search.
The outer session is untouched.

Extension modules are still cached per shell process, so one logout/login is needed when you
want the **real** session to load updated extension code. Use the nested harness for iteration;
log out only when a change is ready to keep.

Paste injection has its own focused harness:

```bash
./scripts/dev-nested-paste.sh
```

It starts a GTK entry inside the nested shell, calls the extension `Paste`, and verifies the
text arrived. The schema default is **Shift+Insert** because it works in terminals, GTK and Qt;
`ctrl+v` is still selectable.

## Models

Not committed. OCR + text embedder + projector are about 855 MiB / 896 MB on disk (30 MB OCR,
310 MB text, 530 MB projector):

```bash
./scripts/fetch-models.sh
```

Text embeddings and the image projector both use **Unsloth**:
`embeddinggemma-2-Q8_0.gguf` and `mmproj-Q8_0.gguf`. The projector is `gemma4v`,
projection_dim 512, and works with the Unsloth Q8 text model. Do **not** use the current
`ggml-org/embeddinggemma-2-GGUF` `main` projector: it is a mis-uploaded `qwen3vl_merger` with
projection_dim 1024 and no audio, and llama.cpp rejects it. The old official revision
`bfcd298762` also works, but Unsloth is the consistent source.

The VLM is optional. `./scripts/fetch-models.sh --vlm` downloads VisionPsy2-850M
q5_k_m-imat plus its mmproj (~692 MB). When installed, image rows and the image preview offer
**Extract with VLM**: copy as Markdown, code, LaTeX or JSON, read text again, or describe the
image. Every result opens a read-only preview with a Copy button. Settings can also enable
**search descriptions**; new images get a short phrase indexed for search. The phrase is not
shown in rows or search results, but **More Info** exposes it on request. The VLM runs in its own
on-demand `llama-server` child.

The dev probe remains available for quality checks:

```bash
cargo run --no-default-features --example vlm_probe -- --dir /path/to/images
```

It prints latency and output for the supported actions and a search caption. See
`docs/DECISIONS.md` ADR-025/ADR-026 for the measured strengths and the additive caption design.

Models default to `${XDG_DATA_HOME:-$HOME/.local/share}/clipshot/models`; override with
`CLIPSHOT_MODEL_DIR`.

llama.cpp b12994 (36 MB Vulkan build, required for semantic search) is fetched separately:

```bash
./scripts/fetch-llama.sh
```

The Vulkan build uses the GPU by default (`-ngl all`) and keeps the CPU backend as fallback.
On this machine it selects the discrete AMD GPU; on a machine with no DRM render node clipshot
passes `-ngl 0` so the CPU is used.

On first start clipshot flips `clip.has_audio_encoder` in the mmproj to false. We never send
audio, and the unused audio encoder is ~328 MB of the 555 MB projector; skipping it saves about
0.4 GB of VRAM without changing image embeddings. There is no separate video encoder: video is
sampled into images and uses the vision encoder.

## Install

```bash
./scripts/install.sh
```

This builds the binary, installs the extension, systemd user unit, hicolor app icons and a
desktop entry, copies a default config, and starts the service. The desktop entry uses
`clipshot --show`, so clicking the app icon in the app grid or dash presents the history window
(or starts the app with the window visible if the service is not running). On Wayland a
**newly installed extension is only discovered at session start**: log out and back in once.
Verify with:

```bash
gnome-extensions info clipshot@izen.local
busctl --user introspect org.clipshot.App /org/clipshot/App
clipshot --doctor
```

## Usage

| Action | Default shortcut |
|---|---|
| Clipboard manager | `Super+Shift+V` |
| Screenshot region | `Print` |
| Screenshot active window | `Shift+Print` |
| Screenshot active monitor | `Alt+Print` |
| OCR region | `Super+Shift+T` |

The app-grid and dash icon is the big transparent `org.clipshot.App` PNG; clicking it runs
`clipshot --show` and presents the same window. The panel button uses the symbolic clipboard
icon. The installed icon files are in `assets/`.

All three GNOME screenshot shortcuts are cleared: `Print` (screenshot UI), `Shift+Print` (full
screenshot) and `Alt+Print` (window screenshot). Restoring them will take those keys back from
clipshot:

```bash
gsettings reset org.gnome.shell.keybindings show-screenshot-ui
gsettings reset org.gnome.shell.keybindings screenshot
gsettings reset org.gnome.shell.keybindings screenshot-window
```

Screenshots play the system screen-capture sound and show a small preview at the bottom-right
for about 2.4 seconds. In the region selector, right-clicking while you are still holding the
left button discards the current rectangle and lets you draw again. The panel icon menu
exposes the three screenshot actions, OCR, Clipboard Manager and Quit. Quit stops the resident
app and removes the panel button/hotkeys; starting clipshot again from the app grid, dash, or
service brings them back. Hotkeys keep working while a top-bar menu, notification/control-center
popover, or app-indicator menu is open; clipshot closes the menu before acting. Screenshot
actions only save a PNG to
`$XDG_PICTURES_DIR/clipshot` (default `~/Pictures/clipshot`) and put the image on the clipboard.
Screenshots are named `clipshot-YYYY-MM-DDTHH:MM:SS.png` in local time; a numeric suffix is
added when two captures share a second. The clipboard manager sees the new clipboard owner,
pulls the image, keeps its own independent
byte-for-byte copy under `$XDG_DATA_HOME/clipshot/images/<sha256>.<ext>` (original format), and
creates the history entry. This applies to any copied image, not just clipshot screenshots.
Screenshots are therefore stored twice — once in Pictures, once in the manager — which is
intentional: the manager is self-contained and unaffected by moving or deleting the Pictures
file. `Forget` removes the manager row and copy, never the Pictures file. Images are OCR'd for
search indexing only — the history window shows `[image]`, never the
OCR text — and are embedded for visual search. OCR region copies the extracted text and creates a
text-only entry; it never saves the image. Unpinned image history is capped at 500 entries / 2 GiB
and aged out oldest-first. Shortcuts are in
`org.clipshot.extensions.clipshot` and can be edited in Settings.

## Clipboard manager

`Super+Shift+V` presents the manager. The search field searches text and image contents; FTS
matches appear first, then the hybrid embedding ranking updates the list after a short pause
in typing. When **Search descriptions** is enabled, generated image descriptions add keyword and
semantic ranks at lower weight; they never replace OCR or image vectors.

- **Filters:** All, Text, Images and Pinned. The filter is applied to the history query and to
  the semantic results.
- **Keyboard:** Up/Down move the selection, Enter pastes text or opens an image preview,
  Ctrl+P pins or unpins the selection, Ctrl+F focuses the search field, Ctrl+A selects all,
  Ctrl+, opens Settings, and Delete forgets the selected item(s) when the list has focus, Ctrl
  is held, or the search field is empty.
- **Multi-select:** Ctrl+click toggles rows, Shift+click selects a range, and Ctrl+A selects every
  visible row. A selection bar appears for two or more rows with Copy (text only), Pin/Unpin and
  Forget. Right-click or ⋮ offers the same batch actions. Clicking empty space or pressing Escape
  clears a multi-selection.
- **Row actions:** the ⋮ button or a right-click offers Paste/Copy/Preview/More Info for text,
  Open Preview/More Info for images, Pin/Unpin and Forget. Image menus also have **Copy text
  (OCR)** when OCR found text, and **Extract with VLM** with Markdown, code, LaTeX, JSON, read
  text and describe. Right-clicking an unselected row while several rows are selected makes that
  row the only selection.
- **More Info:** opens a read-only page with the item type, source, capture time, pin state,
  database ID, SHA-256, stored path, file size and image dimensions, embedding dimensions,
  OCR character count (`used for search, not shown`), and—for described images—the full search
  description, model/prompt version and description embedding. The description can be copied from
  here. Text rows show character and byte counts instead of image fields.
- **Previews:** text opens a read-only preview with a Copy button. An image opens the
  full-resolution manager copy in an in-window canvas with fit/zoom/pan controls (mouse wheel
  zooms, drag pans), **Copy**,
  **Crop** and **Save As…**, plus the **Extract with VLM** menu in the header. Copy uses the normal
  clipboard path and preserves a full image's original bytes and format, so the original refreshes
  its history position; a crop is encoded as PNG and becomes a new image row. Crop mode draws a
  selection and offers **Copy crop** / **Save crop**; Save As writes outside the manager store and
  never overwrites it. A VLM result opens on top of the image preview, so Back returns to that
  preview. Image OCR text is never shown; a search description is shown only on the explicit More
  Info page.
- **Pause:** the header pause button stops recording and shows a banner with Resume.
- **Settings:** the main menu opens an in-window Settings page (Ctrl+,). It shows database item,
  vector, storage and image-file counts; checks SQLite integrity, foreign keys, vector sizes and
  missing image files; runs `VACUUM`/optimize, rebuilds the FTS index, and reindexes missing or
  malformed text and image embeddings with progress. It also shows the llama-server binary,
  embedder and projector, reports whether the embedding server is running, healthy, on GPU or
  CPU, and can start/restart or stop it. A **Sleep after** row changes the idle timeout in
  minutes (default 10, `0` disables); the embedding child stops after that quiet period and
  starts again on demand.
- **Image understanding:** when the VLM model is installed, Settings shows the model and its
  server, toggles image actions, enables **Search descriptions** (off by default), chooses
  whether every image or only images with little OCR text is described, can generate or clear
  descriptions, and sets the VLM idle timeout (default 3 minutes). **Clear** also switches
  descriptions off so the background worker cannot immediately recreate what was removed; turn
  it back on to rebuild (the Generate button is enabled once it is on). Descriptions are additive:
  they never replace OCR text or item vectors, and clearing them restores keyword/image search.
- **Hotkeys:** Settings lists the five global shortcuts. Use the pencil to record a new one
  (Escape cancels, Backspace clears), the reset button to restore the clipshot default, or
  **Restore GNOME screenshot shortcuts** to reset GNOME's Print bindings and clear conflicting
  clipshot screenshot hotkeys. Duplicate clipshot bindings and conflicts with GNOME Shell,
  window-manager and media-key shortcuts are warned; other apps cannot be detected. Modifier-only
  keys (notably Super, GNOME's overview key) cannot be assigned.
- **Empty states:** the window explains an empty history, an empty filter or a search with no
  matches, with Clear Search or Show All Items actions.
- **Indexing status:** every row shows a permanent small status after the source and time:
  `Indexed`, `Not indexed`, `Index failed`, or `Indexing…` with a spinner. The status comes from
  a valid vector and the live embedding task — there is no polling or fake progress. Described
  images add a `Described` check badge, updated live when the caption worker finishes. The footer
  spinner still indicates search or indexing activity.
- **Feedback:** pin, copy, forget (including batch actions) and pause show a short toast.

## Docs

- `AGENTS.md` — rules and workflow for coding agents.
- `docs/ARCHITECTURE.md` — process model, D-Bus contracts, flows, schema.
- `docs/DECISIONS.md` — why the design looks like this.
- `docs/PLATFORM.md` — verified GNOME 50/Wayland facts and traps.
- `docs/VERIFY.md` — stage-by-stage manual verification.
- `docs/SECURITY.md` — secrets, permissions and failure modes.
- `models/README.md` — model files, sizes, hashes and provenance.
- `assets/README.md` — installed icon variants and how they are used.

## Scope

GNOME Wayland only. No X11/XWayland workarounds, no tray/StatusNotifierItem, no network
beyond `127.0.0.1`, no annotation/upload features, no Flatpak. `~/Pictures/clipshot` holds the
user-visible screenshots; the manager keeps independent full-resolution copies under app data in
their original format. The database never holds image bytes: only a thumbnail, the managed path,
OCR text for search, and a vector. The manager never displays the OCR text.

## License

TBD. Do not add a license without the owner's decision.
