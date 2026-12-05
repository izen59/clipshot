# Platform notes (GNOME 50 / Wayland)

What was verified on the target machine, what came from reading upstream code, and what still
needs a live spike.

## Verified environment

| Item | Value |
|---|---|
| OS | Ubuntu 26.04.1 LTS |
| Kernel | 7.0.0-44-generic |
| Session | Wayland |
| Desktop | ubuntu:GNOME |
| GNOME Shell | 50.1 |
| GJS | 1.88.0 |
| GTK / libadwaita | 4.22.4 / 1.9.1 |
| Rust | 1.100.0 |
| ONNX Runtime runtime | 1.23.2 (`libonnxruntime.so.1.23`) |
| llama.cpp tested | b12994 (1.1.1-dev), prebuilt Ubuntu Vulkan x64 |
| GPU | AMD Radeon RX 9060 XT (RADV GFX1200) + integrated Radeon Graphics |

Reproduce:

```bash
gnome-shell --version
gjs --version
pkg-config --modversion gtk4 libadwaita-1
rustc --version
```

## Screenshot D-Bus is blocked for normal clients

Tested directly:

```bash
gdbus call --session --dest org.gnome.Shell.Screenshot \
  --object-path /org/gnome/Shell/Screenshot \
  --method org.gnome.Shell.Screenshot.Screenshot false false /tmp/probe.png
# Error: GDBus.Error:org.freedesktop.DBus.Error.AccessDenied: Screenshot is not allowed
```

Shell 50's `screenshot.js` constructs a `DBusSenderChecker` with only:

- `org.gnome.SettingsDaemon.MediaKeys`
- `org.freedesktop.impl.portal.desktop.gnome`

An extension's Gio call uses the shell's unique bus name, which is not in that allowlist.
Therefore `ScreenshotArea`/`SelectArea` **over D-Bus is denied even from the extension**.
This is why capture uses the `Shell.Screenshot` GObject in-process. The portal fallback is
documented below as a future option; it is not implemented.

## Screenshot GObject API (verified locally)

GJS introspection against the installed typelib:

```text
Shell.Screenshot.screenshot        function
Shell.Screenshot.screenshot_area   function
Shell.Screenshot.screenshot_window function
```

Semantics:

- `screenshot(include_cursor, stream)` — whole desktop.
- `screenshot_area(x, y, w, h, stream)` — area; expect physical stage pixels.
- `screenshot_window(include_frame, include_cursor, stream)` — focused window.

The shell's own D-Bus service scales logical coordinates by
`St.ThemeContext.get_for_stage(global.stage).scale_factor` before `screenshot_area`, and
unscales `SelectArea` output. clipshot's own selector uses physical stage coordinates directly,
so do **not** apply the scale factor twice.

## Clipboard selection API (verified locally)

```text
Meta.Display.get_selection                 function
Meta.Selection.get_mimetypes               function
Meta.Selection.transfer_async              function
Meta.Selection.transfer_finish             function
Meta.Selection.set_owner                   function
Meta.SelectionSourceMemory.new             function
Meta.SelectionType: SELECTION_PRIMARY, SELECTION_CLIPBOARD, SELECTION_DND
```

`global.display.get_selection().connect('owner-changed', (selection, type) => …)` is the
supported-in-practice extension route. `Meta.Selection` is a private Mutter class, but it is
exposed in the typelib and used by GNOME Clipboard History (declares Shell 48–51) and CopyQ's
extension (45–50).

Mutter emits `owner-changed` when `meta_selection_set_owner` receives a different source
object. On Wayland each copy creates a new data source, so repeated copies in the same app
trigger it. XWayland/same-source in-place updates may not trigger it; no popup-open refresh
fallback is implemented yet.

## Global hotkeys

Verified via the shipped Tiling Assistant extension and `Main.wm.addKeybinding`:

```js
Main.wm.addKeybinding(name, settings, Meta.KeyBindingFlags.IGNORE_AUTOREPEAT,
  Shell.ActionMode.NORMAL | Shell.ActionMode.OVERVIEW | Shell.ActionMode.POPUP, handler);
```

`POPUP` is required: GNOME Shell sets the action mode to `Shell.ActionMode.POPUP` while a
top-bar menu, notification/control-center popover or app-indicator menu is open. Without it,
every clipshot hotkey silently stops working until the menu is closed.

All capture actions and the manager leave active panel menus alone:

- **Screenshot region and OCR region**: the selector is a higher modal grab, runs above the
  menu, and the menu remains open after selection. Screenshots include the menu pixels, and OCR
  can target text inside quick settings or the notification list.
- **Screenshot window/monitor/screen**: the menu is not closed. Monitor/screen output includes
  it; window capture still captures only the focused window.
- **Clipboard manager**: menu presentation does not close the menu. The menu keeps the shell's
  modal grab, so the manager window can appear without keyboard focus until the user dismisses
  the menu (click elsewhere or press Escape); it then receives focus normally.

Verified in the nested shell with both quick settings and the notification/date menu open:
selector and menu coexist, the menu survives region/OCR and monitor capture, the captured PNG
contains the menu text, and the manager focuses after the menu is dismissed.

Default shortcuts: `Print` (region), `Shift+Print` (window), `Alt+Print` (monitor),
`Super+Shift+T` (OCR), `Super+Shift+V` (clipboard manager). `Super+V` is already the message tray.
GNOME's built-in `show-screenshot-ui` was `Print`, `screenshot` was `Shift+Print`, and
`screenshot-window` was `Alt+Print`. All three are cleared so the extension can bind
`Print`, `Shift+Print` and `Alt+Print`. The Settings hotkey editor writes the extension schema
through `org.clipshot.Shell`, checks GNOME Shell/WM/media-key schemas for conflicts, and can
restore those three system bindings (clearing clipshot's conflicting screenshot hotkeys). Other
applications' shortcuts are not enumerable through this API. Modifier-only keys such as Super
cannot be assigned (Super alone is the overview key). The three system bindings can still be
cleared directly with:

```bash
gsettings set org.gnome.shell.keybindings show-screenshot-ui "[]"
gsettings set org.gnome.shell.keybindings screenshot "[]"
gsettings set org.gnome.shell.keybindings screenshot-window "[]"
```

## Extension lifecycle

GNOME only scans extension directories at session start. A newly installed extension is not in
`Main.extensionManager` and `gnome-extensions enable` cannot load it until the next login.
`scripts/install.sh` enables it, but **one logout/login is required on Wayland**.

For quick API experiments without reinstalling, use Looking Glass (`Alt+F2`, `lg`) or a nested
shell. Do not implement hot-reload machinery in the product.

## App identity, icons and desktop entry

Verified through the extension's `Debug` method while the history window is focused:

| Identity | Value |
|---|---|
| GTK application ID / Wayland app_id | `org.clipshot.App` |
| Focus window WM_CLASS | `org.clipshot.App` |
| Desktop file | `~/.local/share/applications/org.clipshot.App.desktop` |
| Icon theme name | `org.clipshot.App` |
| Raster icon (small/large) | `~/.local/share/icons/hicolor/256x256/apps/org.clipshot.App.png`, `~/.local/share/icons/hicolor/512x512/apps/org.clipshot.App.png` |
| Symbolic panel icon | `~/.local/share/icons/hicolor/symbolic/apps/org.clipshot.App-symbolic.svg` |

GNOME associates the running window with the desktop file by that name/ID. The full-color
app icon is raster-only so the app grid uses the big transparent composition; a full-color
scalable SVG is deliberately not installed. `clipshot --show` calls `ShowHistory` on the
resident app over D-Bus; the desktop entry uses it. The panel button uses
`org.clipshot.App-symbolic`; the dock and app grid use the PNGs. The panel button fills the
panel height and uses a 10px hpadding so its hover pill matches the other panel indicators.
The button itself follows the `org.clipshot.App` bus name: it is added when the resident app
owns the name and removed on Quit or a crash, so a stopped service leaves no dead panel entry.

## Nested development shell

`gnome-shell --devkit --wayland` is the gjs.guide workflow on GNOME 49+, but Ubuntu 26.04 does
not package `/usr/libexec/mutter-devkit`:

```
Failed to launch devkit: Failed to execute child process "/usr/libexec/mutter-devkit"
```

A headless nested shell still works and is enough for automated verification:

```bash
dbus-run-session -- gnome-shell --headless --wayland \
  --wayland-display=wayland-9 --virtual-monitor 1280x800
```

`scripts/dev-nested.sh` wraps this: private D-Bus session, private Wayland display, current
extension copied into the normal extensions dir, clipshot started with temp
`XDG_DATA_HOME`/`XDG_CONFIG_HOME` and the real models, then screen/window capture, clipboard
ingestion, a generic JPEG copy, the feedback preview and OCR with PASS/FAIL. It also starts
`gnome-text-editor` with a fixture so OCR content can be checked without printing clipboard
contents.

Verified in the harness: screen capture ~200 KB, window capture ~25 KB, three image rows
(two screenshots + one generic JPEG), manager-owned copies, OCR ~0.2–0.65 s, the feedback
preview visible in a screen capture, and image/text search. The outer session remains
untouched. One logout/login is still needed for the real session to load changed extension
code.

## Portal fallback (design notes; not implemented)

From Flameshot's `screengrabber.cpp`:

- call `org.freedesktop.portal.Screenshot.Screenshot(parent_window, options)`;
- subscribe to `org.freedesktop.portal.Request.Response` before the call;
- unique `handle_token`; 15 s timeout; remove the returned file after loading;
- GNOME >= 46 rejects an empty parent string; pass `wayland:` (empty Wayland handle).

Gradia (`image_loaders.py`) uses libportal's interactive screenshot, hides its window and waits
150 ms before calling, then trashes the returned file. Those are the behaviours to copy.

The portal cannot capture an arbitrary window; region/window/monitor/full-screen capture all
use the extension today.
Currently `src/capture.rs` calls the extension only; without it, capture returns an error. These
notes are for a future fallback, not current behaviour.

## Clipboard/paste on GNOME Wayland

- Normal clients cannot read the clipboard while unfocused; this is why the extension exists.
- Setting the clipboard from a normal client requires a visible window on GNOME (Flameshot
  keeps its capture window alive until the transfer completes). The extension avoids this.
- Paste injection uses `Clutter.VirtualInputDevice`:
  - create with `global.stage.context.get_backend().get_default_seat()
    .create_virtual_device(Clutter.InputDeviceType.KEYBOARD_DEVICE)`;
  - `notify_keyval(timestamp, keyval, state)` or `notify_key(keycode, state)`;
  - timestamps are microseconds. A D-Bus-triggered paste has no current event, so clipshot uses
    `GLib.get_monotonic_time()`.

GCH uses Shift+Insert keycodes (42/110); Pano uses Ctrl+V keyvals. In the nested key-catcher
test, Shift+Insert keycodes worked and Ctrl+V keyvals did not; Ctrl+V now uses keycodes
(29/47) and the schema default is Shift+Insert. Before injecting, the extension refuses to paste
when focus is clipshot itself; the comparison must use the real WM class `org.clipshot.app`
(not `clipshot`). An open region selector is cancelled when the app name vanishes or the
extension disables, so a crash cannot leave a modal overlay grabbing input.

## ONNX Runtime

- `ort` defaults to downloading ORT 1.31. The repo uses `default-features = false`,
  `load-dynamic`, `api-23` so it loads the installed 1.23 library.
- `main.rs` calls `ocr::ensure_ort_dylib_path()`, which sets
  `ORT_DYLIB_PATH=/usr/lib/x86_64-linux-gnu/libonnxruntime.so.1.23` if unset.
- `libonnxruntime-dev` is not required.

## llama.cpp

- b12994 **Vulkan** prebuilt runs on this machine and contains `gemma-embedding2`, `qwen35`,
  `qwen3vl`. The pinned archive is `llama-b12994-bin-ubuntu-vulkan-x64.tar.gz`
  (`147b0ea4…`); the plain `ubuntu-x64` archive is CPU-only.
- The tarball is fetched to `~/.local/share/clipshot/llama/b12994`; a wrapper in
  `~/.local/share/clipshot/bin/llama-server` sets `LD_LIBRARY_PATH`.
- `src/infer.rs` passes `-ngl all` when `/dev/dri/renderD*` exists, otherwise `-ngl 0`. With no
  usable GPU the Vulkan backend is skipped/fails soft and the CPU backend runs the model.
  Verified with an invalid Vulkan ICD and with `libvulkan.so.1` hidden: the server still starts
  and embeds on CPU.
- On this machine `--list-devices` shows `Vulkan0: AMD Radeon RX 9060 XT (RADV GFX1200)` and
  `Vulkan1: AMD Radeon Graphics (RADV RENOIR)`; the default main GPU is Vulkan0 (discrete).
- `/v1/embeddings` handles both text and images; screenshots use the mmproj path below.
- Measured here: warm text query ~30 ms, image embed ~0.26 s first / ~0.07 s warm on Vulkan;
  CPU fallback image embed is ~3.2 s. The vision projector is offloaded by default
  (`--mmproj-offload`).

## Image embeddings

Use the **Unsloth** pair for both components:

- `embeddinggemma-2-Q8_0.gguf` (text, `gemma-embedding2`, embedding_length 512, out 768)
- `mmproj-Q8_0.gguf` (`gemma4v`, projection_dim 512, audio projection 512)

The current `ggml-org/embeddinggemma-2-GGUF` `main` projector is **not** the right file: GGUF
metadata says `clip.projector_type = qwen3vl_merger`, `projection_dim = 1024`, and it has no
audio encoder. llama.cpp rejects it against the 512-d text GGUF. The older official revision
`bfcd298762` is correct too, but Unsloth is the consistent source.

Verified with the Unsloth pair on llama.cpp b12994, solid red/blue 64×64 PNGs:

- cos(red image, blue image) = **0.891**
- cos(red image, text "port already in use") = **0.604**
- output 768-d, truncated to 256 + L2; image embed is ~3.2 s on CPU and ~0.26 s on the Vulkan
  GPU.

The llama-server command uses `--mmproj` with `--ctx-size/--batch-size/--ubatch-size 4096`.
Without the projector, image input returns `500 image input is not supported`; image rows then
fall back to OCR-text vectors.

## Vision-only projector

The Unsloth mmproj advertises both encoders:

- vision tensors: **225.9 MB**
- audio tensors: **327.6 MB**
- projector tensors: **1.3 MB**

llama.cpp loads every advertised modality, even though clipshot only sends images. On first
server start `src/mmproj.rs` flips `clip.has_audio_encoder` from true to false in place and
leaves the audio tensors on disk; llama.cpp then loads vision only. Measured VRAM delta for the
embedding server on the RX 9060 XT:

- original mmproj: **1.60 GB**
- vision-only metadata: **1.19 GB**
- saving: **~0.4 GB**; image embed stays at ~0.07 s warm

The patched file hash is `6fa5d0913d818ddb9fb161d81661cdbb783f57f4a64744c4a309244ace65f742`
(original `90e7b023…`). `scripts/fetch-models.sh` accepts either, so it does not re-download a
patched model. There is no video encoder in the model; video frames are images.

## VLM

VisionPsy2-850M is `qwen35` (LM) + `qwen3vl_merger` (mmproj) and runs on the same b12994 Vulkan
build. `src/vlm.rs` starts a second `llama-server` with:

```bash
-m vlm/VisionPsy2-850M-q5_k_m-imat.gguf \
  --mmproj vlm/mmproj-VisionPsy2-850M-q8.gguf \
  --jinja --chat-template-kwargs '{"enable_thinking":false}' \
  --image-min-tokens 64 --image-max-tokens 8192 \
  --ctx-size 16384 -ngl all --no-webui
```

`--chat-template-kwargs` is required: otherwise Qwen3.5 puts the answer in `reasoning_content`
and returns an empty `content`. Verified on the RX 9060 XT: warm search caption ~0.2–0.4 s,
read-text ~0.3 s, code ~1.1 s, LaTeX ~0.8 s, Markdown table ~1.1–3.0 s; first request includes
about 1 s of server start/model load; the child uses ~1.2 GB VRAM. The server log is
`~/.local/share/clipshot/llama-vlm.log`.

Translation of short French/German phrases is unreliable, and CSV output ignores quoting for
thousands separators and invents chart values; neither action is shipped. See ADR-025/ADR-026.
On a 1080×1440 cursive handwriting page, read-text took ~3.0 s and made one substantive word
error (`rouse` → `reuse`), while OCR produced dozens; Markdown also preserved the title and
paragraph breaks.

Image actions use the same child. Search descriptions are opt-in (`vlm_captions`, default false)
and default to `sparse` coverage (`vlm_caption_all`, default false): only images with OCR text
missing or under 80 characters are described. The caption prompt requests English; the text
embedding model is multilingual, so caption vectors can still match non-English queries
semantically. Captions live in `captions`, `captions_fts` and
`caption_vectors`; search adds them at RRF weight 0.5. The VLM idle timeout is
`vlm_idle_minutes` (default 3) and is independent of the embedding child.

## Screenshot feedback

After the app saves and copies a screenshot it calls `ScreenshotFeedback(png: ay)` on the
extension. The extension:

- plays `Meta.SoundPlayer.play_from_theme('screen-capture', ...)`;
- decodes the PNG with GdkPixbuf and paints it with `St.ImageContent` in a rounded `St.BoxLayout`
  at the bottom-right of the primary monitor (max 360x240);
- fades in for 140 ms, holds for 2.4 s, fades out for 320 ms, then destroys the actor.

No file is written for the preview; the bytes come over D-Bus. Only the latest preview is kept.
Headless sessions may have no audio device, so the sound call fails soft.

## OCR confirmation sound

After OCR finds text, stores the row and sets the clipboard, the app calls `OcrFeedback()` on the
extension. The extension plays `Meta.SoundPlayer.play_from_theme('complete', ...)` and returns
immediately. There is no preview. The sound is deliberately tied to the completed clipboard write,
not to the end of the region drag, so a cancelled selection or an empty OCR result stays silent.
It also fails soft when the session has no audio device.

## Screenshot tool vs clipboard manager

- Screenshot modes: save the original PNG to `$XDG_PICTURES_DIR/clipshot` (`0600`) and copy
  `image/png` through `St.Clipboard.set_content`; then request the sound/preview feedback. No
  database, OCR or embedding happens here. Full-screen capture remains D-Bus-only with no menu
  entry or hotkey.
- `SetClipboardImage` and `SetClipboardImageMime` must not suppress `owner-changed`; the manager
  needs the notification. `_ignoreUntil` stays for `SetClipboardText`/`Paste` only. The MIME
  method validates the supported types and sniffs the bytes when unsure; a pre-1.6.2 extension
  falls back to `SetClipboardImage` with PNG bytes from the app.
- Clipboard manager: pull formats/data, ingest text or a supported raster image
  (PNG/JPEG/WebP/BMP). Images get an independent, byte-for-byte copy at `$XDG_DATA_HOME/clipshot/images/<sha256>.<ext>` (`0600`), preserving the
  original format, plus a WebP thumbnail, OCR text and an image vector. No hardlinks.
- OCR region: selection → text only → clipboard text + text history row; no image file.
- Region selectors (`AreaSelector`) are one full-stage modal widget. Right-click during a
  left-button drag resets `_start`/`_last`, hides the rectangle and keeps the selector open;
  the next left press starts a fresh region.
- The manager window shows thumbnails and a truncated OCR preview; More Info shows the full OCR
  text and caption. The outward `Search` D-Bus method still returns `[image]`. Clicking an image
  opens the full-resolution manager copy in an in-window preview page.

## Embedder measured on this machine

Unsloth EmbeddingGemma-2 Q8, llama-server b12994 Vulkan, 4 threads:

- first `embed_document` (includes server start + 310 MB model load): **1.05 s**
- warm query embed: **19 ms CPU**, **~30 ms Vulkan**
- image embed: **~0.26 s first / ~0.07 s warm Vulkan**, **~3.2 s CPU**
- output 768-d, truncated to 256 and L2-normalized; norms 1.000000
- doc/query cosine on the `EADDRINUSE` / “port already in use” pair: **0.807**
- `cargo run --release --no-default-features --example embed_probe` reproduces it.

## OCR measured on this machine

PP-OCRv6 small det+rec, 4 ORT threads, release build:

- 800×600 16-line fixture: first **625 ms** (model load), warm **498 ms**
- 1280×800 full-screen image OCR: **~750 ms**
- 1232×668 window image OCR: **~470 ms**
- det long side adapts: 800 for small regions, 1280 for ≥1200, 1600 for ≥2000
- rec width clamped to [320, 3200] (the model's deployment maximum), confidence-filtered,
  single-glyph lines dropped. A 960 px cap compressed a 1024 px/13 px line enough to drop
  characters; 3200 px is correct.
- synthetic 1024×186 13 px paragraph: 100% character accuracy after the width fix (the same
  image scored 30% at 960 px)
- `cargo run --release --no-default-features --example ocr_probe -- IMAGE` reproduces the fixture.

Confidence filtering matters for full-screen/window images: without it the recognizer emits
CJK-looking noise from tiny UI glyphs. The nested 1280×800 capture now yields 0 CJK characters
while still containing the fixture text and `EADDRINUSE`.

## HiDPI and multi-monitor

- `Meta.Display.get_current_monitor`, `get_monitor_geometry`, `get_monitor_index_for_rect`,
  `get_monitor_scale` are available.
- Region selection is in stage coordinates; screen capture is whole-desktop by default;
  monitor capture uses the current monitor geometry.
- Region and OCR work in the real session. Window/monitor capture is exercised by the nested
  harness; re-check both in the real session after keybinding changes. Mixed 1x/1.5x/2x
  fractional-scaling setups are not formally verified; do not assume per-monitor scale handling
  without testing.

## Reference projects

Read for design only; not installed or executed here:

- Flameshot — portal full-screen capture + Qt overlay, GNOME parent-window and clipboard quirks.
- Gradia — libportal interactive screenshot, temp copy + trash original; Tesseract OCR.
- GNOME Clipboard History (MIT) — owner-changed, Shift+Insert, debounce, KDE password hint.
- CopyQ (GPL-3) — GNOME extension exposing a pull-based clipboard D-Bus service.
- GPaste Integration — old (Shell 3.16); UX inspiration only.

Do not copy GPL code into this project; implement protocols independently.
