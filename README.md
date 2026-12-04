# clipshot

GNOME-only clipboard history with OCR capture and hybrid search. One resident Rust process plus a thin GNOME Shell extension.

> **Status: v1 feature-complete (S0–S4).** Clipboard text history, one-window searchable UI, region/window/screen/monitor capture, PP-OCRv6 OCR, EmbeddingGemma-2 + llama-server supervision, hybrid FTS/vector search, pin/forget/pause, backfill and paste injection are in place. The nested harness verifies capture, OCR, semantic search, pin/forget/pause and Shift+Insert paste injection. Remaining: the real-session region overlay + four-app paste matrix. The VLM table action is post-v1.

## Why both a Rust app and an extension?

GNOME Wayland forbids normal applications from reading another app's clipboard, grabbing global hotkeys, drawing a desktop selection overlay, or synthesizing paste. Only the shell can do those. The shell cannot run SQLite, ONNX OCR or llama.cpp efficiently. So:

- **`clipshot` (Rust)** is the program: storage, search, OCR, embeddings, one GTK window.
- **`extension/` (GJS)** is the hands: clipboard events, hotkeys, panel, capture, paste.

They speak over D-Bus. There is no webview, Python, Electron, or second UI process.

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
- `sqlite3` CLI is optional, for manual verification.

```bash
sudo apt install libgtk-4-dev libadwaita-1-dev sqlite3
```

## Build and test

The core library builds and tests **without GTK**:

```bash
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
data/config (real models), runs screen and window capture + OCR, and prints PASS/FAIL with
artifacts. The outer session is untouched.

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

Not committed. OCR + embedder are 341 MB:

```bash
./scripts/fetch-models.sh
```

The VLM/table model is deferred (`./scripts/fetch-models.sh --vlm`). Models default to
`${XDG_DATA_HOME:-$HOME/.local/share}/clipshot/models`; override with `CLIPSHOT_MODEL_DIR`.

llama.cpp b12994 (24 MB, required for semantic search) is fetched separately:

```bash
./scripts/fetch-llama.sh
```

## Install

```bash
./scripts/install.sh
```

This builds the binary, installs the extension and systemd user unit, copies a default
config, and starts the service. On Wayland a **newly installed extension is only discovered
at session start**: log out and back in once. Verify with:

```bash
gnome-extensions info clipshot@izen.local
busctl --user introspect org.clipshot.App /org/clipshot/App
clipshot --doctor
```

## Usage

| Action | Default shortcut |
|---|---|
| Clipboard history | `Super+Shift+V` |
| Capture region | `Super+Shift+S` |
| Capture active window | `Super+Shift+W` |
| Capture full screen | `Super+Shift+F` |
| Capture active monitor | `Super+Shift+M` |

The panel icon also exposes all capture modes, history, pause and quit. Shortcuts are in
`org.clipshot.extensions.clipshot` and can be changed with `dconf-editor` or a prefs UI later.

## Docs

- `AGENTS.md` — rules and workflow for coding agents.
- `docs/ARCHITECTURE.md` — process model, D-Bus contracts, flows, schema.
- `docs/DECISIONS.md` — why the design looks like this.
- `docs/PLATFORM.md` — verified GNOME 50/Wayland facts and traps.
- `docs/VERIFY.md` — stage-by-stage manual verification.
- `docs/SECURITY.md` — secrets, permissions and failure modes.

## Scope

GNOME Wayland only. No X11/XWayland workarounds, no tray/StatusNotifierItem, no network
beyond `127.0.0.1`, no annotation/upload features, no Flatpak. Originals of screenshots are
never stored; only a thumbnail and extracted text.

## License

TBD. Do not add a license without the owner's decision.
