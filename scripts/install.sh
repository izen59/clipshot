#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
CONFIG_HOME="${XDG_CONFIG_HOME:-$HOME/.config}"
EXT_DIR="$DATA_HOME/gnome-shell/extensions/clipshot@izen.local"
BIN_DIR="$HOME/.local/bin"
UNIT_DIR="$CONFIG_HOME/systemd/user"
ICON_DIR="$DATA_HOME/icons/hicolor"
APP_DIR="$DATA_HOME/applications"

echo "repo: $ROOT"

if ! command -v cargo >/dev/null; then
  echo "cargo is required" >&2
  exit 1
fi
if ! pkg-config --exists gtk4 libadwaita-1 2>/dev/null; then
  echo "GTK4/libadwaita development packages are missing." >&2
  echo "Run: sudo apt install libgtk-4-dev libadwaita-1-dev sqlite3" >&2
  exit 1
fi

echo "build   release binary with GUI"
(cd "$ROOT" && cargo build --release --features gui)

install -Dm755 "$ROOT/target/release/clipshot" "$BIN_DIR/clipshot"

echo "install icons and desktop entry"
install -d "$ICON_DIR/symbolic/apps" "$ICON_DIR/256x256/apps" \
  "$ICON_DIR/512x512/apps" "$APP_DIR"
# GNOME prefers a scalable full-color icon at app-grid sizes; the old one
# produced a small clipboard on a dark tile, so the full-color app icon is
# raster-only and the scalable icon is the symbolic panel glyph.
rm -f "$ICON_DIR/scalable/apps/org.clipshot.App.svg"
install -m644 "$ROOT/assets/org.clipshot.App-symbolic.svg" \
  "$ICON_DIR/symbolic/apps/org.clipshot.App-symbolic.svg"
install -m644 "$ROOT/assets/org.clipshot.App.png" \
  "$ICON_DIR/256x256/apps/org.clipshot.App.png"
install -m644 "$ROOT/assets/org.clipshot.App-512.png" \
  "$ICON_DIR/512x512/apps/org.clipshot.App.png"
sed "s|@BIN@|$BIN_DIR/clipshot|g" "$ROOT/packaging/org.clipshot.App.desktop.in" \
  > "$APP_DIR/org.clipshot.App.desktop"
chmod 644 "$APP_DIR/org.clipshot.App.desktop"
if command -v update-desktop-database >/dev/null; then
  update-desktop-database "$APP_DIR" >/dev/null 2>&1 || true
fi
if command -v gtk-update-icon-cache >/dev/null; then
  gtk-update-icon-cache -f -t "$ICON_DIR" >/dev/null 2>&1 || true
fi

echo "install extension"
rm -rf "$EXT_DIR"
install -d "$EXT_DIR/schemas"
install -m644 "$ROOT/extension/metadata.json" "$EXT_DIR/metadata.json"
install -m644 "$ROOT/extension/extension.js" "$EXT_DIR/extension.js"
install -m644 "$ROOT/extension/stylesheet.css" "$EXT_DIR/stylesheet.css"
install -m644 "$ROOT/extension/schemas/org.clipshot.keys.gschema.xml" \
  "$EXT_DIR/schemas/org.clipshot.keys.gschema.xml"
glib-compile-schemas "$EXT_DIR/schemas"

if [ ! -f "$CONFIG_HOME/clipshot/config.json" ]; then
  install -d "$CONFIG_HOME/clipshot"
  install -m600 "$ROOT/config.example.json" "$CONFIG_HOME/clipshot/config.json"
  echo "config  $CONFIG_HOME/clipshot/config.json"
fi

echo "install systemd unit"
install -d "$UNIT_DIR"
install -m644 "$ROOT/packaging/clipshot.service" "$UNIT_DIR/clipshot.service"

if command -v systemctl >/dev/null; then
  systemctl --user daemon-reload || true
  systemctl --user import-environment WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP 2>/dev/null || true
  systemctl --user enable clipshot.service || true
  systemctl --user restart clipshot.service || systemctl --user start clipshot.service || true
fi

if command -v gnome-extensions >/dev/null; then
  gnome-extensions enable clipshot@izen.local 2>/dev/null || true
fi

cat <<EOF

Installed:
  binary     $BIN_DIR/clipshot
  icon       $ICON_DIR/symbolic/apps/org.clipshot.App-symbolic.svg
  icon       $ICON_DIR/256x256/apps/org.clipshot.App.png
  icon       $ICON_DIR/512x512/apps/org.clipshot.App.png
  desktop    $APP_DIR/org.clipshot.App.desktop
  extension  $EXT_DIR
  service    $UNIT_DIR/clipshot.service

On Wayland, GNOME only discovers a newly installed extension at session start.
Log out and back in once, then verify with:
  gnome-extensions info clipshot@izen.local
  busctl --user introspect org.clipshot.App /org/clipshot/App
  journalctl --user -u clipshot -n 50 --no-pager

Models and llama.cpp are separate:
  ./scripts/fetch-models.sh
  ./scripts/fetch-llama.sh
  $BIN_DIR/clipshot --doctor
EOF
