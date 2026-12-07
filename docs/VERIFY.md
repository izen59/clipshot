# Verification

Run the relevant block after each stage. Report failures with the exact command and output.

## 0. Core (works before GTK dev packages)

```bash
cargo fmt --all -- --check
cargo check --lib --no-default-features
cargo test  --lib --no-default-features
cargo clippy --lib --no-default-features -- -D warnings
```

Expected: formatting clean, tests pass, no clippy warnings.

## 1. Build the GUI

Prerequisite:

```bash
sudo apt install libgtk-4-dev libadwaita-1-dev libonnxruntime1.23 libvulkan1 \
  curl sqlite3
cargo build --release --features gui
cargo clippy --all-targets --features gui -- -D warnings
```

Then:

```bash
./target/release/clipshot --version
./target/release/clipshot --doctor
```

`--doctor` must print GTK/libadwaita versions, GNOME Shell 50.1, OCR model presence, embedder
presence, extension presence and the DB path.

### App icon and desktop entry

```bash
./scripts/install.sh
test ! -e ~/.local/share/icons/hicolor/scalable/apps/org.clipshot.App.svg
test -f ~/.local/share/icons/hicolor/symbolic/apps/org.clipshot.App-symbolic.svg
test -f ~/.local/share/icons/hicolor/256x256/apps/org.clipshot.App.png
test -f ~/.local/share/icons/hicolor/512x512/apps/org.clipshot.App.png
desktop-file-validate ~/.local/share/applications/org.clipshot.App.desktop
clipshot --show
```

Expected: the desktop file validates, `org.clipshot.App` resolves to the PNGs at all sizes,
`clipshot --show` presents the window without starting a second service, the app grid shows
the big transparent clipboard with no dark tile or second border, and the panel button shows
the clipboard outline instead of `edit-copy-symbolic`. Hover the panel button: the pill should
fill the panel height and match the width/spacing of the other indicators, with the glyph
centered. Changing `extension.js` or `stylesheet.css` requires one logout/login on Wayland.
While the window is focused,
`gdbus call --session --dest org.clipshot.Shell --object-path /org/clipshot/Shell
--method org.clipshot.Shell.Debug` reports `"focus":"org.clipshot.App"`.

## 2. Skeleton and extension acceptance

Terminal A:

```bash
./target/release/clipshot --hidden
# or, once installed:
journalctl --user -u clipshot -f
```

Terminal B:

```bash
busctl --user introspect org.clipshot.App /org/clipshot/App
busctl --user call org.clipshot.App /org/clipshot/App org.clipshot.App ShowHistory
busctl --user call org.clipshot.App /org/clipshot/App org.clipshot.App Capture
busctl --user call org.clipshot.App /org/clipshot/App org.clipshot.App Search su "test" 10
```

Expected:

- introspection lists `Capture`, `CaptureWindow`, `CaptureScreen`, `CaptureMonitor`,
  `OcrRegion`, `ShowHistory`, `ShowHistoryFor`, `Search`, `Pause`, `Resume`, `Pinned`,
  `Forget`, `Quit`, `NotifyClipboardChanged`, and property `Paused`;
- `ShowHistory` presents the window;
- a journal/log line appears for the call;
- `Search` returns an empty array before any history exists.

Install the extension:

```bash
./scripts/install.sh
# log out and back in once, then:
gnome-extensions info clipshot@izen.local
```

Expected: enabled, no errors; panel icon appears. Press `Super+Shift+V`; the window presents.
Check `journalctl --user -u clipshot -n 20` for the D-Bus method. Introspect the extension
service and confirm `ScreenshotFeedback`, `OcrFeedback` and `SetClipboardImageMime` are present:

```bash
busctl --user introspect org.clipshot.Shell /org/clipshot/Shell
```

## 3. S1 — clipboard text

1. Copy three different strings in three apps.
2. Restart the service: `systemctl --user restart clipshot`.
3. Inspect:

```bash
sqlite3 ~/.local/share/clipshot/clip.db \
  'select id, kind, source_app, pinned, substr(text,1,40) from items order by ts desc;'
```

Expected: all three present, newest first. Copying an existing string again must not add a row;
its `ts` moves to the top (`select ts from items where sha256=...`).

Pause:

```bash
busctl --user call org.clipshot.App /org/clipshot/App org.clipshot.App Pause
# copy something; it must not appear
busctl --user call org.clipshot.App /org/clipshot/App org.clipshot.App Resume
```

Secrets:

```bash
cargo test --lib --no-default-features secrets
```

Expected: excluded app, API key, PEM, JWT, assignment, Luhn card, size and independent-toggle tests
pass.
Copy a password from KeePassXC; it must not appear. Copy `sk-` text; it must not appear.

## 4. S2 — UI and paste

Measure:

```bash
# from a shell while the window is warm (opened once before)
time busctl --user call org.clipshot.App /org/clipshot/App org.clipshot.App ShowHistory
```

Target: the call returns in <50 ms. Then the real manual matrix:

| App | Enter pastes? | Focus returned? |
|---|---|---|
| GNOME Text Editor | must pass | must pass |
| GNOME Terminal | must pass | must pass |
| Firefox | must pass | must pass |
| VS Code | must pass | must pass |

Automated injection check (no logout):

```bash
./scripts/dev-nested-paste.sh
```

Expected: `PASS: shift+insert paste injection` and `items after self-copy suppression: 0`.
The real four-app matrix above still needs the real session.

Also verify:

- after paste, no duplicate history row was created by clipshot's own write;
- Esc hides the window and leaves the clipboard unchanged;
- clicking another window does not trigger a paste; the manager is a normal window and stays open.

If focus or paste fails on 1+ apps, stop and switch to the shell-native quick-picker fallback
described in ADR-004. Do not paper over it with delays.

### Clipboard manager window

1. `Super+Shift+V`: the search field is focused and the first row is selected.
2. Type a word that only appears in a screenshot's OCR text (e.g. `port`). The image row appears
   with a truncated OCR preview (five lines maximum); More Info shows the full text with a copy
   button. Keyword results update immediately; semantic results may replace them after a short
   typing pause.
3. Click All, Text, Images and Pinned. Images shows only thumbnails; Pinned shows pinned rows;
   Text shows only text rows.
4. Press Down/Up; Enter pastes the selected text. On an image, Enter opens the preview page. A
   plain click does the same as Enter.
5. With at least 20 rows, scroll to older items, Ctrl+click one, then Shift+click a nearby
   row: the list must stay where it is and the range must extend from the Ctrl-clicked row, not
   from row 1. Hold Ctrl and click several rows: each row toggles and a selection bar appears
   with `N selected`, Copy, Pin/Unpin and Forget. Ctrl+A selects every visible row. Click empty
   space or press Escape to clear the multi-selection before Escape closes the window.
6. With two or more rows selected, press Delete. All selected rows disappear, their
   manager-owned image copies are removed (Pictures files stay), the selection bar hides, and a
   toast reports the count. Repeat with the bar's Forget button and with the right-click/⋮
   `Forget N Items` entry.
7. Select several text rows and use Copy: the text is joined with newlines. Batch Copy must
   never include image OCR text. Pin/Unpin applies to every selected row and keeps the selection
   after refresh.
8. Open the row menu with ⋮ or right-click on a single row: Paste, Copy and Preview for text;
   Open Preview for images; Pin/Unpin and Forget. Right-clicking an unselected row while several
   are selected makes it the only selection; right-clicking a selected row keeps the batch
   selection and offers the batch actions.
9. Open a text preview; Copy puts the text on the clipboard and shows a toast. Back returns to
   the list.
10. Open an image preview; the full-resolution manager copy is shown, not the thumbnail and not
    OCR text. Back returns to the list.
11. Click pause; the banner and Resume appear and recording stops. Resume hides the banner.
12. Search a nonsense word or filter to Images with no images; the empty state offers Clear
    Search or Show All Items.
13. Switch the system between light and dark style; text, selection, chips and previews stay
    readable.

### Settings

1. Open the main menu and choose Settings, or press `Ctrl+,`. The page shows item, text, image,
   pinned, vector and missing-vector counts plus database and image-store sizes. Escape or the
   back arrow returns to the list.
2. Click Check on a normal database. Integrity becomes `Healthy · quick_check ok · 0 foreign-key
   issues · 0 malformed vectors · 0 missing image files` and a toast confirms it. Rename one
   manager-owned image file under `$XDG_DATA_HOME/clipshot/images` and check again: the report
   must show a missing image file; restore the file afterwards.
3. Click Reindex when vectors are missing or malformed. The row shows progress, each affected
   row updates its embedding badge, and the finished toast reports the count. Text and image rows
   must both be recovered; an image whose file is missing falls back to its stored OCR text.
   Missing or malformed caption vectors are rebuilt from their stored description text.
   Reindex with no missing/malformed vectors reports `Nothing to reindex`.
4. Click Optimize. The database size should shrink or stay the same and a toast confirms the
   operation. Click Rebuild Index; keyword search must still return the same rows afterwards.
5. The embedding server section shows the llama-server binary, embedder/projector readiness and
   whether the child is stopped, running, healthy and on GPU/CPU. `Start`/`Restart` must launch
   it and the status must become `Running … healthy`; `Stop` must terminate the process and
   update the status. Confirm with `pgrep -af llama-server`.
6. Set **Sleep after** to `1`. Run a search that starts the server, then leave the app idle for
   about 90 seconds. The child must stop (`pgrep -af llama-server`) while the manager stays
   running; refresh Settings to see the stopped state. The next embedding/search must start it
   again. Set the row back to `10` and confirm the value persists in `config.json`. Set it to
   `0`, start the server, and verify it stays running past the idle period.
7. Settings actions must not delete or modify `~/Pictures/clipshot`.

### Privacy and filtering

1. Open Settings: the Privacy and filtering group shows six switches (excluded apps, API keys,
   PEM blocks, JWTs, password assignments, card numbers), all on, and the default excluded-app
   list in the entry row.
2. Turn **API keys** off, copy a fake `sk-...` value, and confirm a row appears. Turn it back on
   and repeat: the value must be dropped. Use fake values and Forget the test row afterwards.
3. Repeat with **Payment card numbers** and a Luhn-valid fake number such as `4111 1111 1111
   1111`; it must be stored only while the card filter is off.
4. Edit **Excluded applications**, add a test name, press Apply, reopen Settings, and confirm the
   list is trimmed/deduplicated and persisted in `config.json`. Remove the test name.
5. If a password manager is available, turn the excluded-app filter off and copy from it: the
   item must appear. Turn the filter back on and repeat: it must be dropped.
6. Add a custom regex to `patterns` in `config.json`, restart, and confirm it still filters even
   with the built-in switches off. Remove it afterwards.
7. Toggling filters or editing exclusions must not add, remove or modify existing history rows,
   and text/image size limits must remain active.

### Hotkeys

1. Open Settings: the Hotkeys group lists Clipboard manager, Screenshot region/window/monitor
   and OCR region with their current accelerators. GNOME screenshot bindings are shown below,
   and conflicts appear in each row's subtitle.
2. Click the pencil on a row and press a new combination. The row updates immediately; press the
   new combination while another window is focused to confirm it works. Escape cancels a
   recording and Backspace clears the binding. Modifier-only keys such as Super are rejected;
   use Super plus another key.
3. Try a duplicate (the same key on two rows) and a key used by GNOME (e.g. another Shell/WM
   action). Both must show a warning but must not crash or silently alter the system binding.
4. Click the reset arrow on a row: it returns to the clipshot default. Confirm the change is
   present in `org.clipshot.extensions.clipshot` and survives a logout/login.
5. Click **Restore GNOME screenshot shortcuts**. GNOME's Print/Shift+Print/Alt+Print bindings must
   be restored and clipshot's three conflicting screenshot hotkeys cleared; the system row and
   conflict warnings update. Pressing Print then opens GNOME's screenshot UI, not clipshot.
6. While recording, other clipshot hotkeys must not fire; closing the Settings page, pressing
   Escape, or closing the window must re-enable them.

### Embedding status

1. Open the manager. Every row has a small status after the source and time: `Indexed`,
   `Not indexed`, `Index failed`, or `Indexing…` with a spinner.
2. Copy a large image or take a screenshot, then open the manager immediately. The new row may
   show `Indexing…`; when the vector is stored it becomes the permanent `Indexed` text. The row
   stays in place and keeps its selection.
3. Point `CLIPSHOT_MODEL_DIR` at a directory with no embedder and copy an image. The row shows
   `Index failed` and keyword search still works.
4. A row with no vector and no active task shows `Not indexed`. Restart the app while a row is
   unindexed; it must show `Not indexed`, not a spinner that never stops.
5. Confirm the status changes without the list jumping: the selected row stays selected and the
   scroll position is stable.

## 5. S3 — capture + OCR

Preferred automated check, no logout required:

```bash
cargo build --release --features gui
./scripts/dev-nested.sh
```

Expected: `PASS: nested screenshot/clipboard harness`, two saved Pictures PNGs, three standalone
manager-owned copies (two screenshots + one generic JPEG) under `$XDG_DATA_HOME/clipshot/images`,
byte-for-byte and not hardlinks, clipboard image PASS, two image rows with OCR text, one image
vector per image, `preview pixels: PASS` for the feedback overlay, `Search("port already in
use")` returning a screenshot row, and `Forget` removing the manager copy while leaving the
Pictures file. The generic JPEG must be stored with
a `.jpg` extension and the clipboard must advertise `image/jpeg`; the manager also sniffs the real
format. The script prints its temp artifact directory. `Item::display_text` is unit-tested to
render image rows as `[image]` on the outward Search API, while `Item::row_text` exposes the OCR
preview in the manager window.

Screenshot actions themselves perform no OCR. The clipboard manager OCRs the copied image for
indexing; rows show a truncated OCR preview and More Info shows the full text. `OcrRegion` shares
the detector/recognizer and filters low-confidence/single-glyph lines. If OCR text is noisy, raise
`MIN_REC_CONFIDENCE` or `MIN_BOX_HEIGHT` in `src/ocr.rs` and re-run the probe.

Real-session checks:

Models:

```bash
./scripts/fetch-models.sh
```

Expected: three OCR files verified; sizes 9,880,512 / 21,159,378 / 74,947.

Extension menu/shortcut checks:

```bash
gsettings get org.gnome.shell.keybindings show-screenshot-ui
gsettings get org.gnome.shell.keybindings screenshot
gsettings get org.gnome.shell.keybindings screenshot-window
# expected: @as [] for all three (Print, Shift+Print and Alt+Print unbound)
```

The panel icon menu should show only Screenshot region, Screenshot window, Screenshot monitor,
OCR region, then Clipboard Manager and Quit. There is no full-screen item, no Pause item and no
W/F/M/O shortcut. Pause recording is only in the manager window header.

Hotkeys with a menu open: open quick settings, the notification list, or an app-indicator menu
and press `Super+Shift+V`, `Super+Shift+T` and `Print`. Each shortcut must still fire while the
menu/popover is open. For all three, the menu must stay open. `Print`/`Super+Shift+T` draw the
selector above it and leave it open afterward; a region screenshot must contain the menu pixels
and OCR must read text inside it. `Super+Shift+V` presents the manager behind the menu; the
manager may stay unfocused until the menu is dismissed, then it must focus. Window/monitor
captures also leave the menu open, and monitor/screen output includes it. GNOME sets the action
mode to `Shell.ActionMode.POPUP` for those menus; omitting `POPUP` from the keybinding
registration makes every clipshot hotkey silently dead until the menu closes.

Quit lifecycle: with the panel button visible, choose Quit. The resident app must exit
(`busctl --user list | grep org.clipshot.App` returns nothing) and the panel button must
disappear. Start clipshot again from the app grid or dash: the window opens and the panel
button returns. On logout, the journal must not show a `Gjs-CRITICAL` mentioning
`ClipshotIndicator`.

Region selector cancel: start dragging a region, then press the right mouse button while still
holding the left button. The rectangle should disappear while the dimmed selector stays open;
release, then drag a new region normally. Escape still cancels the whole selector.

Capture checks:

1. Screenshot region: with quick settings or the notification list open, press `Print`, then
   drag around a paragraph.
   - the selection overlay appears above the open menu;
   - the menu stays open behind the overlay and remains open after the drag;
   - the system screenshot sound plays;
   - a small preview of the captured image appears bottom-right and fades after ~2.4 s;
   - the clipboard contains `image/png` (paste the image into a document);
   - a PNG appears in `~/Pictures/clipshot`, named `clipshot-YYYY-MM-DDTHH:MM:SS.png` in
     local time (a `-N` suffix means two captures shared the same second);
   - only after the clipboard notification, a new image item appears with a thumbnail and a
     manager-owned path under `~/.local/share/clipshot/images`. The row shows a truncated OCR
     preview; More Info shows the full extracted text;
   - the thumbnail is visible in the list and clicking it opens the full-resolution preview;
   - deleting or renaming the Pictures PNG does not break the preview (independent copy);
   - `Forget` removes the manager copy but leaves `~/Pictures/clipshot` alone;
   - focus returns to the app you were in.
2. Non-screenshot image: copy an image in Firefox/Nautilus. A manager row appears with no
   Pictures file, and its full-resolution copy is under `~/.local/share/clipshot/images`.
3. OCR region: with quick settings or the notification list open, press `Super+Shift+T`, drag
   around text inside the menu.
   - the menu stays open behind the selector and after OCR completes;
   - the clipboard contains the text;
   - a short confirmation sound plays after the text is on the clipboard (not when the drag
     ends);
   - a text-only history row is created;
   - no image file and no thumbnail are added.
   - with no readable text in the region, nothing is copied and no sound plays.
4. Screenshot window: focus a text window, `Shift+Print`; the saved PNG is the window, not
   the desktop; the thumbnail/preview matches.
5. Screenshot monitor: with quick settings open, `Alt+Print`; the saved PNG matches the current
   monitor and contains the menu. The menu must still be open afterward.
6. Clipboard manager: `Super+Shift+V` opens the manager.
7. Disable the extension, restart the app, try region capture. Expected: capture returns an
   error (`capture cancelled or empty`/D-Bus failure); there is no portal fallback yet.
   The manager and search still work.

After changing `extension.js`, log out/in once: Wayland caches extension modules. Until then the
old module keeps running.

HiDPI/multi-monitor: confirm region/window/monitor at the current scale, then mixed 1x/1.5x/2x
setups. Check for offset/half-sized selections and double scaling before claiming support.

Performance:

```bash
# capture an 800x600 paragraph and read the app's own timing log
journalctl --user -u clipshot -n 50 | grep -i ocr
```

Measured reference on the target CPU: det ~76 ms at 800 long side; warm end-to-end ~0.56 s
for a 1024×186 13 px paragraph and ~0.50 s for a 3800×158 13 px paragraph, including model
load amortisation. The old <500 ms target is exceeded slightly by the small-text fixture but
accuracy is the priority. If a 13 px paragraph drops letters, check `REC_MAX_WIDTH` in
`src/ocr.rs`; it must stay 3200, not 960.

## 6. S4 — embeddings

```bash
./scripts/fetch-llama.sh
./target/release/clipshot --doctor
systemctl --user restart clipshot
```

Expected: `llama-server` found, embedder found. Start the embedding child with a search, then
confirm the GPU path:

```bash
busctl --user call org.clipshot.App /org/clipshot/App org.clipshot.App Search su "test" 1
sleep 2
~/.local/share/clipshot/bin/llama-server --list-devices | grep Vulkan
journalctl --user -u clipshot -n 20 | grep 'embedding server'
ps -C llama-server -o args= | grep -- '-ngl all'
```

On a GPU machine the journal says `embedding server on GPU (Vulkan)`, the device list includes
a `Vulkan0` entry and the server has `-ngl all`. On a machine with no `/dev/dri/renderD*` the
journal says `CPU` and the server has `-ngl 0`.

The first server start after a fresh model download also logs
`disabled the unused audio encoder in the mmproj`; afterwards the projector hash is
`6fa5d091…`, subsequent starts do not log the patch again, and
`./scripts/fetch-models.sh --embed` still reports `ok`.
The audio tensors remain in the file but are not loaded. On an existing install,
`./scripts/fetch-models.sh --embed` must name `EmbeddingGemma-2 mmproj Q8`; the
VisionPsy2 projector belongs only under `vlm/` and must never be written to `embed/`.

Copy the string
`Error: listen EADDRINUSE: address already in use 127.0.0.1:8080`, then search:

```bash
busctl --user call org.clipshot.App /org/clipshot/App org.clipshot.App Search \
  su "port already in use" 10
```

Expected: the `EADDRINUSE` item in the top 3 (after embeddings are backfilled/ingested).

The nested harness performs this automatically: it captures a fixture containing `EADDRINUSE`,
waits for vectors, then calls `Search("port already in use")` and requires the screenshot row id
in the result. A passing run means embeddings, server supervision and RRF are working end to end.
Image rows return `[image]` from `Search`, so OCR text is not exposed by the outward API (the
manager rows/More Info do show it).

Screenshot rows embed the image through the pinned mmproj revision. Expect no
`image embedding unavailable` line; the semantic query above should retrieve a screenshot either
from its stored OCR text (FTS) or its image vector. If the projector is missing, the stored OCR
text is embedded instead.

Kill the child (`pkill -f llama-server`) and search again:

- FTS results still work immediately;
- the next embedding request starts a fresh child (no backoff yet), so semantic ranking returns
  after the model reload;
- if the binary/model is missing, search stays FTS-only and capture/OCR still work.

Backfill:

```bash
./target/release/clipshot --backfill
sqlite3 ~/.local/share/clipshot/clip.db 'select count(*) from vectors;'
```

Expected: the vector count rises for missing text and image rows; image rows use the managed
file and fall back to OCR text if it is missing. The command reports how many rows were embedded
and how many failed instead of stopping at the first bad row.

## 7. Installation

```bash
./scripts/install.sh
systemctl --user status clipshot
gnome-extensions info clipshot@izen.local
```

Expected: service active, extension enabled, one logout/login after first install.

## 8. VLM probe (dev-only)

```bash
./scripts/fetch-models.sh --vlm
cargo run --no-default-features --example vlm_probe -- --dir /path/to/images
```

Expected:

- The server starts once on GPU (Vulkan) or CPU, and the probe stops it at the end.
- Each image prints the selected action output, elapsed seconds and character count, plus a
  short search caption.
- A table image yields a correct Markdown table; a code screenshot yields exact code; equations
  yield LaTeX; a receipt yields JSON; rotated text and cursive handwriting are transcribed.
- No VLM output appears in the app or its journal; only the manual probe prints it.

## 9. VLM image actions and search descriptions

1. `./scripts/fetch-models.sh --vlm`, restart clipshot, open Settings → **Image understanding**.
   The VLM model and projector must show `ready`; the server can be started/stopped here.
2. Right-click an image row (or use its ⋮ menu): **Extract with VLM** must list Markdown, code,
   LaTeX, JSON, Read text again and Describe. The image preview header has the same menu. An image
   with OCR text must also show **Copy text (OCR)**; copying it must put the extracted text on the
   clipboard, and the same text must be visible in the row preview and More Info.
3. Choose **Copy as code** on a code screenshot. A `VLM · Code` preview must open with the exact
   code in a monospace view; the Copy button sets the clipboard. The result must not create a
   history row by itself.
4. Run **Read text again** on a handwritten page and compare with OCR: expect punctuation,
   spelling and paragraph structure to improve substantially.
5. Enable **Search descriptions**. With **Describe every image** off, only images with missing or
   very short OCR text are described; turn it on to describe everything. Settings must show the
   described/total count and progress when **Generate** is used.
6. Copy an image with no OCR text, wait for its caption, and search for a word from that caption.
   The image row must appear (as `[image]` when no OCR exists); the description must not appear in
   the row or search output.
7. The image row must now show the `Described` check badge. Open **More Info** and verify it shows
   the full description, the full OCR text (when present), model/prompt version,
   description-embedding dimensions, image file size and dimensions, vector dimensions, SHA-256
   and path. The description and OCR copy buttons must set the clipboard. Text rows must open More
   Info with character/byte counts instead of image fields.
8. Disable descriptions or press **Clear**: the **Search descriptions** toggle must switch off,
   `Described` badges disappear after refresh, caption rows are gone, keyword/vector search
   returns to its previous results, and OCR text/image vectors are untouched. Enabling the toggle
   (then using **Generate**) must start a new pass; clearing must not be undone automatically.
9. Set **Sleep after** for the VLM, leave it idle, and confirm the server stops; the next action
   restarts it. `Quit` must leave no `llama-server` child behind.
10. `clipshot --doctor` must report `vlm: ok`; `clipshot --backfill` must generate missing
    descriptions when search descriptions are enabled.
11. The journal must contain IDs, timings and error classes only — no image text, captions or
    action results.

## 10. Image preview controls

1. Open an image from the list. The preview must start fitted with a bottom toolbar showing zoom
   out, percentage, zoom in, Fit, 1:1, Copy, Crop and Save As.
2. Zoom in/out and press Fit/1:1; the percentage and picture size must change. The mouse wheel
   zooms;
   dragging the image pans when it is larger than the viewport.
3. Press Copy on the full image. The clipboard must contain the image in its original format
   (`image/png`, `image/jpeg`, `image/webp` or `image/bmp`); the original item is deduped and
   refreshed in history (no duplicate row with the same SHA).
4. Press Crop, drag a rectangle, and check the displayed source-pixel size. **Copy crop** must put
   a PNG of exactly that size on the clipboard and create a new image history row. **Cancel**
   must clear the selection and restore normal zoom/pan.
5. **Save crop** / **Save As…** must open the file dialog in `~/Pictures/clipshot` with
   `clipshot-<id>[-crop].png`. Saving must write the expected dimensions, must not add history,
   and must refuse to overwrite the manager-owned image path.
6. Open **Extract with VLM** from the image preview, choose an action, then press Back or Escape.
   It must return to the image preview, not the clipboard list.
7. Very large images should not freeze the window while copying or saving; encode/write work runs
   off the GTK thread.

## 11. Troubleshooting

| Symptom | Check |
|---|---|
| `conflicting ownership for name org.clipshot.App` | another clipshot instance; `systemctl --user status clipshot`, `pgrep -af clipshot` |
| hotkeys do nothing | extension enabled? logged out/in after install? `journalctl -f -o cat /usr/bin/gnome-shell` |
| `Screenshot is not allowed` | expected for D-Bus capture; our code must not use it |
| OCR model errors | `clipshot --doctor`; rerun `scripts/fetch-models.sh`; checksum mismatch means redownload |
| `libonnxruntime.so` not found | `ls /usr/lib/x86_64-linux-gnu/libonnxruntime.so.1.23`; set `ORT_DYLIB_PATH` |
| app starts but no clipboard events | Copy a new value; look for clipboard ingest/drop lines in `journalctl --user -u clipshot`; verify the extension's owner-changed listener |
| capture says extension unavailable | expected; there is no portal fallback—enable the extension/log in again |
| llama-server not ready | `~/.local/share/clipshot/bin/llama-server --version`; port conflict; check journal |

Never include clipboard contents in a report or log.
