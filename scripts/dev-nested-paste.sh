#!/usr/bin/env bash
# Focused paste-injection test in a headless nested GNOME Shell.
set -euo pipefail

if [ "${CLIPSHOT_NESTED:-0}" != 1 ]; then
    exec dbus-run-session -- env CLIPSHOT_NESTED=1 "$0" "$@"
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="$ROOT/target/release/clipshot"
EXT="$HOME/.local/share/gnome-shell/extensions/clipshot@izen.local"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/clipshot-paste.XXXXXX")"
DISPLAY_NAME="wayland-$((RANDOM % 100 + 20))"

SHELL_PID=""; APP_PID=""; TERM_PID=""
cleanup() {
    [ -n "$TERM_PID" ] && kill "$TERM_PID" 2>/dev/null || true
    # SIGTERM does not run Rust destructors; reap llama-server before the app.
    [ -n "$APP_PID" ] && pkill -P "$APP_PID" 2>/dev/null || true
    [ -n "$APP_PID" ] && kill "$APP_PID" 2>/dev/null || true
    [ -n "$SHELL_PID" ] && kill "$SHELL_PID" 2>/dev/null || true
    wait 2>/dev/null || true
}
trap cleanup EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$TMP/data" "$TMP/config"
install -d "$EXT/schemas"
install -m644 "$ROOT/extension/extension.js" "$EXT/extension.js"
install -m644 "$ROOT/extension/metadata.json" "$EXT/metadata.json"
install -m644 "$ROOT/extension/stylesheet.css" "$EXT/stylesheet.css"
install -m644 "$ROOT/extension/schemas/org.clipshot.keys.gschema.xml" "$EXT/schemas/"
glib-compile-schemas "$EXT/schemas"
export GSETTINGS_SCHEMA_DIR="$EXT/schemas"

echo "STEP extension installed"

gnome-shell --headless --wayland --wayland-display="$DISPLAY_NAME" \
    --virtual-monitor 1280x800 > "$TMP/shell.log" 2>&1 &
SHELL_PID=$!
for _ in $(seq 1 80); do [ -S "$XDG_RUNTIME_DIR/$DISPLAY_NAME" ] && break; sleep 0.25; done
[ -S "$XDG_RUNTIME_DIR/$DISPLAY_NAME" ] || fail "no nested display"
export WAYLAND_DISPLAY="$DISPLAY_NAME" GDK_BACKEND=wayland

gnome-extensions enable clipshot@izen.local 2>/dev/null || true
sleep 1
gnome-extensions info clipshot@izen.local | grep -E 'Enabled|State'
gnome-extensions info clipshot@izen.local | grep -q 'State: ACTIVE' || fail "extension not active"

XDG_DATA_HOME="$TMP/data" XDG_CONFIG_HOME="$TMP/config" \
    CLIPSHOT_MODEL_DIR="$HOME/.local/share/clipshot/models" \
    CLIPSHOT_LLAMA_SERVER="$HOME/.local/share/clipshot/bin/llama-server" \
    ORT_DYLIB_PATH=/usr/lib/x86_64-linux-gnu/libonnxruntime.so.1.23 \
    "$BIN" --hidden > "$TMP/app.log" 2>&1 &
APP_PID=$!
for _ in $(seq 1 80); do busctl --user list 2>/dev/null | grep -q org.clipshot.App && break; sleep 0.25; done
busctl --user list 2>/dev/null | grep -q org.clipshot.App || fail "app not on nested bus"
echo "STEP app ready"

try_shortcut() {
    local shortcut=$1 out=$2
    rm -f "$out"
    gsettings set org.clipshot.extensions.clipshot paste-shortcut "'$shortcut'"
    if [ "${PASTE_TEST_APP:-keytest}" = keytest ]; then
        python3 "${CLIPSHOT_KEYTEST:-$ROOT/scripts/key-catcher.py}" "$out" > "$TMP/keytest.log" 2>&1 &
    else
        ptyxis -s -- bash -c "timeout 8 cat > '$out'" > "$TMP/ptyxis.log" 2>&1 &
    fi
    TERM_PID=$!
    sleep 3
    echo "focus: $(gdbus call --session --dest org.clipshot.Shell --object-path /org/clipshot/Shell --method org.clipshot.Shell.Debug | grep -o '"focus":"[^"]*"')"
    gdbus call --session --dest org.clipshot.Shell --object-path /org/clipshot/Shell \
        --method org.clipshot.Shell.RememberFocus >/dev/null
    gdbus call --session --dest org.clipshot.Shell --object-path /org/clipshot/Shell \
        --method org.clipshot.Shell.Paste "nested paste test" >/dev/null
    sleep 6
    kill "$TERM_PID" 2>/dev/null || true
    wait "$TERM_PID" 2>/dev/null || true
    TERM_PID=""
    echo "shortcut=$shortcut file='$(cat "$out" 2>/dev/null || true)'"
}

try_shortcut ctrl+v "$TMP/paste-ctrl.txt"
if ! grep -q 'nested paste test' "$TMP/paste-ctrl.txt" 2>/dev/null; then
    try_shortcut shift+insert "$TMP/paste-insert.txt"
fi

gsettings reset org.clipshot.extensions.clipshot paste-shortcut 2>/dev/null || true

if grep -q 'nested paste test' "$TMP/paste-ctrl.txt" 2>/dev/null; then
    echo "PASS: ctrl+v paste injection"
elif grep -q 'nested paste test' "$TMP/paste-insert.txt" 2>/dev/null; then
    echo "PASS: shift+insert paste injection"
else
    echo "FAIL: paste injection (artifacts: $TMP)" >&2
    tail -30 "$TMP/app.log" >&2 || true
    exit 1
fi

rows=$(sqlite3 "$TMP/data/clipshot/clip.db" 'select count(*) from items;' 2>/dev/null || echo 0)
echo "items after self-copy suppression: $rows"
echo "artifacts: $TMP"
