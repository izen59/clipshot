#!/usr/bin/env bash
# Headless nested GNOME Shell harness.
#
# Runs the current extension and the release binary on a private D-Bus session
# and a private Wayland display, exercises screen/window capture and image
# embedding, and prints PASS/FAIL. Nothing about the real session is restarted.
#
# Ubuntu 26.04 does not package /usr/libexec/mutter-devkit, so `gnome-shell
# --devkit` cannot open a visible nested window here. The headless shell still
# provides a real compositor, extension environment, screenshot path, clipboard
# and D-Bus, which is enough for automated verification.
set -euo pipefail

if [ "${CLIPSHOT_NESTED:-0}" != 1 ]; then
    exec dbus-run-session -- env CLIPSHOT_NESTED=1 "$0" "$@"
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="$ROOT/target/release/clipshot"
MODELS="${CLIPSHOT_MODEL_DIR:-$HOME/.local/share/clipshot/models}"
ORT_LIB="${ORT_DYLIB_PATH:-/usr/lib/x86_64-linux-gnu/libonnxruntime.so.1.23}"
DISPLAY_NAME="wayland-$((RANDOM % 100 + 20))"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/clipshot-nested.XXXXXX")"
DATA="$TMP/data"
CONFIG="$TMP/config"
EXT="$HOME/.local/share/gnome-shell/extensions/clipshot@izen.local"

SHELL_PID=""
APP_PID=""
EDITOR_PID=""

cleanup() {
    [ -n "$EDITOR_PID" ] && kill "$EDITOR_PID" 2>/dev/null || true
    # SIGTERM does not run Rust destructors, so reap the embedding child first.
    [ -n "$APP_PID" ] && pkill -P "$APP_PID" 2>/dev/null || true
    [ -n "$APP_PID" ] && kill "$APP_PID" 2>/dev/null || true
    [ -n "$SHELL_PID" ] && kill "$SHELL_PID" 2>/dev/null || true
    wait 2>/dev/null || true
}
trap cleanup EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

[ -x "$BIN" ] || fail "missing $BIN; run: cargo build --release --features gui"
[ -f "$MODELS/ocr/det.onnx" ] || fail "missing OCR models; run ./scripts/fetch-models.sh"

mkdir -p "$DATA" "$CONFIG"

echo "install extension snapshot"
install -d "$EXT/schemas"
install -m644 "$ROOT/extension/extension.js" "$EXT/extension.js"
install -m644 "$ROOT/extension/metadata.json" "$EXT/metadata.json"
install -m644 "$ROOT/extension/stylesheet.css" "$EXT/stylesheet.css"
install -m644 "$ROOT/extension/schemas/org.clipshot.keys.gschema.xml" \
    "$EXT/schemas/org.clipshot.keys.gschema.xml"
glib-compile-schemas "$EXT/schemas"

echo "start headless nested shell on $DISPLAY_NAME"
gnome-shell --headless --wayland --wayland-display="$DISPLAY_NAME" \
    --virtual-monitor 1280x800 > "$TMP/shell.log" 2>&1 &
SHELL_PID=$!

for _ in $(seq 1 80); do
    [ -S "$XDG_RUNTIME_DIR/$DISPLAY_NAME" ] && break
    sleep 0.25
done
[ -S "$XDG_RUNTIME_DIR/$DISPLAY_NAME" ] || {
    tail -40 "$TMP/shell.log" >&2
    fail "nested Wayland socket did not appear"
}

export WAYLAND_DISPLAY="$DISPLAY_NAME"
export GDK_BACKEND=wayland

gnome-extensions enable clipshot@izen.local 2>/dev/null || true
sleep 1

echo "--- extension state"
gnome-extensions info clipshot@izen.local | grep -E 'Enabled|State'
gnome-extensions info clipshot@izen.local | grep -q 'State: ACTIVE' || fail "extension not ACTIVE"

echo "--- shell debug"
gdbus call --session --dest org.clipshot.Shell --object-path /org/clipshot/Shell \
    --method org.clipshot.Shell.Debug | tee "$TMP/debug.txt"

echo "start app (temp data/config, real models)"
LLAMA_SERVER="${CLIPSHOT_LLAMA_SERVER:-$HOME/.local/share/clipshot/bin/llama-server}"

XDG_DATA_HOME="$DATA" XDG_CONFIG_HOME="$CONFIG" XDG_PICTURES_DIR="$TMP/pictures" \
    CLIPSHOT_MODEL_DIR="$MODELS" ORT_DYLIB_PATH="$ORT_LIB" \
    CLIPSHOT_LLAMA_SERVER="$LLAMA_SERVER" \
    "$BIN" --hidden > "$TMP/app.log" 2>&1 &
APP_PID=$!

for _ in $(seq 1 80); do
    busctl --user list 2>/dev/null | grep -q 'org.clipshot.App' && break
    sleep 0.25
done
busctl --user list 2>/dev/null | grep -q 'org.clipshot.App' || fail "app did not own org.clipshot.App"

echo "start text fixture inside nested shell"
printf 'clipshot nested test\nThe quick brown fox jumps over the lazy dog.\nEADDRINUSE port 8080\n' \
    > "$TMP/fixture.txt"
gnome-text-editor "$TMP/fixture.txt" > "$TMP/editor.log" 2>&1 &
EDITOR_PID=$!
sleep 3

echo "--- capture screen"
busctl --user call org.clipshot.App /org/clipshot/App org.clipshot.App CaptureScreen
for _ in $(seq 1 40); do
    [ -f "$DATA/clipshot/clip.db" ] && \
        [ "$(sqlite3 "$DATA/clipshot/clip.db" 'select count(*) from items;' 2>/dev/null || echo 0)" -ge 1 ] && break
    sleep 0.5
done

echo "--- capture window"
busctl --user call org.clipshot.App /org/clipshot/App org.clipshot.App CaptureWindow || true
for _ in $(seq 1 40); do
    [ "$(sqlite3 "$DATA/clipshot/clip.db" 'select count(*) from items;' 2>/dev/null || echo 0)" -ge 2 ] && break
    sleep 0.5
done

echo "--- saved screenshots"
saved="$(find "$TMP/pictures/clipshot" -maxdepth 1 -name '*.png' 2>/dev/null | wc -l)"
echo "$saved file(s)"
[ "$saved" -ge 2 ] || fail "expected two saved screenshot files"
while IFS= read -r name; do
    echo "$name" \
        | grep -Eq '^clipshot-[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(-[0-9]+)?\.png$' \
        || fail "screenshot filename is not ISO timestamped: $name"
done < <(find "$TMP/pictures/clipshot" -maxdepth 1 -name '*.png' -printf '%f\n')

echo "--- screenshot feedback preview"
python3 - "$TMP/feedback-blue.png" "$TMP/feedback-screen.png" <<'PY'
import sys, time
import gi
gi.require_version("GdkPixbuf", "2.0")
from gi.repository import GdkPixbuf, Gio, GLib

EXT_BUS = "org.clipshot.Shell"
EXT_PATH = "/org/clipshot/Shell"
EXT_IFACE = "org.clipshot.Shell"

# A distinctive solid-blue image; the preview should paint it bottom-right.
pixbuf = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, False, 8, 120, 80)
pixbuf.fill(0x0000FFFF)
pixbuf.savev(sys.argv[1], "png", [], [])
data = open(sys.argv[1], "rb").read()

bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
bus.call_sync(
    EXT_BUS, EXT_PATH, EXT_IFACE, "ScreenshotFeedback",
    GLib.Variant("(ay)", (data,)), None, Gio.DBusCallFlags.NONE, 5000, None)
time.sleep(0.6)

result = bus.call_sync(
    EXT_BUS, EXT_PATH, EXT_IFACE, "CaptureScreen", None,
    GLib.VariantType.new("(ay)"), Gio.DBusCallFlags.NONE, 20000, None)
png = bytes(result.unpack()[0])
open(sys.argv[2], "wb").write(png)

shot = GdkPixbuf.Pixbuf.new_from_file(sys.argv[2])
w, h = shot.get_width(), shot.get_height()
channels = shot.get_n_channels()
stride = shot.get_rowstride()
pixels = shot.get_pixels()
found = False
for y in range(h):
    for x in range(w):
        offset = y * stride + x * channels
        r, g, b = pixels[offset], pixels[offset + 1], pixels[offset + 2]
        if b > 200 and r < 60 and g < 60:
            found = True
            break
    if found:
        break
print("preview pixels:", "PASS" if found else "MISSING")
sys.exit(0 if found else 1)
PY
[ $? -eq 0 ] || fail "screenshot preview was not visible on screen"

echo "--- copied generic JPEG (no Pictures file)"
python3 - "$TMP/generic.jpg" <<'PY'
import sys
import gi
gi.require_version("GdkPixbuf", "2.0")
from gi.repository import GdkPixbuf, Gio, GLib

pixbuf = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, False, 8, 224, 224)
pixbuf.fill(0xCC1E1EFF)
pixbuf.savev(sys.argv[1], "jpeg", [], [])

data = open(sys.argv[1], "rb").read()
bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
bus.call_sync(
    "org.clipshot.Shell",
    "/org/clipshot/Shell",
    "org.clipshot.Shell",
    "SetClipboardImage",
    GLib.Variant("(ay)", (data,)),
    None,
    Gio.DBusCallFlags.NONE,
    -1,
    None,
)
PY
gdbus call --session --dest org.clipshot.Shell --object-path /org/clipshot/Shell \
    --method org.clipshot.Shell.GetClipboardFormats | grep -q image/jpeg \
    || fail "generic JPEG was not advertised as image/jpeg"
for _ in $(seq 1 40); do
    [ "$(sqlite3 "$DATA/clipshot/clip.db" 'select count(*) from items where kind="image";' 2>/dev/null || echo 0)" -ge 3 ] && break
    sleep 0.5
done
generic="$(sqlite3 "$DATA/clipshot/clip.db" "select count(*) from items where kind='image' and path like '%.jpg';")"
[ "$generic" -ge 1 ] || fail "generic JPEG was not stored with its original extension"
[ "$(find "$TMP/pictures/clipshot" -maxdepth 1 -name '*.png' | wc -l)" = 2 ] \
    || fail "manager created a Pictures file for a generic clipboard image"

echo "--- manager-owned image copies"
managed_dir="$DATA/clipshot/images"
managed="$(find "$managed_dir" -maxdepth 1 -type f 2>/dev/null | wc -l)"
echo "$managed full-resolution copy/copies"
[ "$managed" -ge 3 ] || fail "manager did not keep full-resolution image copies"
indexed="$(sqlite3 "$DATA/clipshot/clip.db" "select count(*) from items where kind='image' and path like '$managed_dir/%';")"
[ "$indexed" -ge 3 ] || fail "image rows do not point at manager-owned copies"

# Every manager copy is a standalone, byte-for-byte copy with its recorded hash.
while IFS='|' read -r path sha; do
    [ -f "$path" ] || fail "managed image missing: $path"
    [ "$(stat -c %h "$path")" = "1" ] || fail "managed image is hardlinked: $path"
    actual="$(sha256sum "$path" | cut -d' ' -f1)"
    [ "$actual" = "$sha" ] || fail "managed image bytes do not match its SHA-256"
done < <(sqlite3 -separator '|' "$DATA/clipshot/clip.db" \
    "select path, sha256 from items where kind='image' and path is not null;")

# Each visible screenshot has a matching independent manager copy.
for picture in "$TMP"/pictures/clipshot/*.png; do
    hash="$(sha256sum "$picture" | cut -d' ' -f1)"
    matches="$(sqlite3 "$DATA/clipshot/clip.db" "select count(*) from items where kind='image' and sha256='$hash' and path like '$managed_dir/%';")"
    [ "$matches" -ge 1 ] || fail "saved screenshot has no manager copy: $picture"
done

echo "--- clipboard image formats"
gdbus call --session --dest org.clipshot.Shell --object-path /org/clipshot/Shell \
    --method org.clipshot.Shell.GetClipboardFormats | grep -Eq 'image/(png|jpeg|webp|bmp)' \
    && echo "clipboard image: PASS" || echo "clipboard image: not present"

echo "--- wait for embeddings"
for _ in $(seq 1 90); do
    images="$(sqlite3 "$DATA/clipshot/clip.db" 'select count(*) from items where kind="image";' 2>/dev/null || echo 0)"
    vectors="$(sqlite3 "$DATA/clipshot/clip.db" 'select count(*) from vectors;' 2>/dev/null || echo 0)"
    [ "$images" -ge 1 ] && [ "$vectors" -ge "$images" ] && break
    sleep 0.5
done
images="$(sqlite3 "$DATA/clipshot/clip.db" 'select count(*) from items where kind="image";')"
vectors="$(sqlite3 "$DATA/clipshot/clip.db" 'select count(*) from vectors;')"
echo "image rows=$images vectors=$vectors"
[ "$images" -ge 3 ] || fail "expected two screenshots and one generic image"
[ "$vectors" -ge "$images" ] || fail "screenshots were not embedded"

echo "--- screenshots are OCR'd for search only"
ocr_rows="$(sqlite3 "$DATA/clipshot/clip.db" 'select count(*) from items where kind="image" and text is not null;')"
echo "image rows with OCR text=$ocr_rows"
[ "$ocr_rows" -ge 1 ] || fail "screenshots were not OCR'd for search"

echo "--- semantic search"
SEARCH="$(busctl --user call org.clipshot.App /org/clipshot/App org.clipshot.App Search su 'port already in use' 10)"
found=0
for id in $(sqlite3 "$DATA/clipshot/clip.db" 'select id from items where kind="image";'); do
    if echo "$SEARCH" | grep -q "\"$id\""; then
        found=1
    fi
done
if [ "$found" = 1 ]; then
    echo "semantic search: PASS (screenshot row found via its indexed OCR text; OCR text hidden)"
else
    fail "semantic search did not return the screenshot row"
fi

echo "--- pause/pin/forget"
busctl --user call org.clipshot.App /org/clipshot/App org.clipshot.App Pause
busctl --user get-property org.clipshot.App /org/clipshot/App org.clipshot.App Paused
busctl --user call org.clipshot.App /org/clipshot/App org.clipshot.App Resume
id="$(sqlite3 "$DATA/clipshot/clip.db" 'select id from items order by ts desc limit 1;')"
[ -n "$id" ] || fail "no item id for pin/forget"
busctl --user call org.clipshot.App /org/clipshot/App org.clipshot.App Pinned sb "$id" true
for _ in $(seq 1 20); do
    pinned="$(sqlite3 "$DATA/clipshot/clip.db" "select pinned from items where id=$id;")"
    [ "$pinned" = "1" ] && break
    sleep 0.1
done
[ "$pinned" = "1" ] || fail "pin did not persist"
managed_path="$(sqlite3 "$DATA/clipshot/clip.db" "select path from items where id=$id;")"
busctl --user call org.clipshot.App /org/clipshot/App org.clipshot.App Forget s "$id"
for _ in $(seq 1 20); do
    remaining="$(sqlite3 "$DATA/clipshot/clip.db" "select count(*) from items where id=$id;")"
    [ "$remaining" = "0" ] && break
    sleep 0.1
done
[ "$remaining" = "0" ] || fail "forget did not delete item"
if [ -n "$managed_path" ] && [ -e "$managed_path" ]; then
    fail "forget did not remove the manager-owned image copy"
fi

echo "--- app log"
grep 'clipshot:' "$TMP/app.log" | tail -25 || true

echo "--- shell capture lines"
grep -i 'clipshot: capture' "$TMP/shell.log" | tail -10 || true

echo "--- stored rows (lengths only)"
sqlite3 "$DATA/clipshot/clip.db" \
    'select id, kind, length(thumb), length(text) from items order by ts asc;'

if ! grep -q 'screenshot copied' "$TMP/app.log"; then
    fail "screenshot tool did not copy the image; see $TMP/app.log"
fi
if ! grep -q 'stored clipboard image' "$TMP/app.log"; then
    fail "clipboard manager did not ingest the copied image; see $TMP/app.log"
fi
if ! grep -q 'bytes=0' "$TMP/app.log" && ! grep -q 'capture screen produced' "$TMP/shell.log"; then
    fail "screen capture did not produce bytes"
fi
if [ "$(sqlite3 "$DATA/clipshot/clip.db" 'select count(*) from items where kind="image";')" -lt 1 ]; then
    fail "no image row stored"
fi

echo "--- panel indicator follows app lifetime"
panel_state() {
    gdbus call --session --dest org.clipshot.Shell --object-path /org/clipshot/Shell \
        --method org.clipshot.Shell.Debug
}
panel_state | grep -q '"indicator":true' \
    || fail "panel indicator is missing while the app is running"

busctl --user call org.clipshot.App /org/clipshot/App org.clipshot.App Quit
for _ in $(seq 1 40); do
    busctl --user list 2>/dev/null | grep -q 'org.clipshot.App' || break
    sleep 0.25
done
if busctl --user list 2>/dev/null | grep -q 'org.clipshot.App'; then
    fail "Quit did not stop the resident app"
fi
sleep 0.5
panel_state | grep -q '"indicator":false' \
    || fail "panel indicator did not disappear after Quit"

XDG_DATA_HOME="$DATA" XDG_CONFIG_HOME="$CONFIG" XDG_PICTURES_DIR="$TMP/pictures" \
    CLIPSHOT_MODEL_DIR="$MODELS" ORT_DYLIB_PATH="$ORT_LIB" \
    CLIPSHOT_LLAMA_SERVER="$LLAMA_SERVER" \
    "$BIN" --hidden > "$TMP/app-after-quit.log" 2>&1 &
APP_PID=$!
for _ in $(seq 1 80); do
    busctl --user list 2>/dev/null | grep -q 'org.clipshot.App' && break
    sleep 0.25
done
busctl --user list 2>/dev/null | grep -q 'org.clipshot.App' \
    || fail "app did not restart after Quit"
sleep 0.5
panel_state | grep -q '"indicator":true' \
    || fail "panel indicator did not return when the app restarted"

echo "PASS: nested screenshot/clipboard harness"
echo "artifacts: $TMP"
