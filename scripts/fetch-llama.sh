#!/usr/bin/env bash
set -euo pipefail

LLAMA_BUILD="${LLAMA_BUILD:-b12994}"
# Vulkan build: uses the GPU by default and still contains the CPU backend for
# machines without a usable GPU. The plain ubuntu-x64 archive is CPU-only.
LLAMA_SHA="${LLAMA_SHA256:-147b0ea4283bd75a1bce2a09fba0d8668527765812426befdf0aca80efcc42c2}"
ARCHIVE="llama-${LLAMA_BUILD}-bin-ubuntu-vulkan-x64.tar.gz"
URL="https://github.com/ggml-org/llama.cpp/releases/download/${LLAMA_BUILD}/${ARCHIVE}"

DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/clipshot"
BIN_DIR="$DATA_DIR/bin"
DEST="$DATA_DIR/llama/${LLAMA_BUILD}"
WRAPPER="$BIN_DIR/llama-server"

mkdir -p "$BIN_DIR" "$DATA_DIR/llama"

if [ -x "$WRAPPER" ] && "$WRAPPER" --version >/dev/null 2>&1 \
    && [ -f "$DEST/libggml-vulkan.so" ] && [ "${LLAMA_FORCE:-0}" != 1 ]; then
  echo "ok      llama-server (Vulkan) already present at $WRAPPER"
  "$WRAPPER" --version | head -1
  exit 0
fi

if ! command -v curl >/dev/null; then
  echo "curl is required" >&2
  exit 1
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "fetch   $ARCHIVE"
curl --fail --location --retry 3 --progress-bar "$URL" -o "$tmp/$ARCHIVE"

if ! printf '%s  %s\n' "$LLAMA_SHA" "$tmp/$ARCHIVE" | sha256sum -c --status; then
  echo "checksum mismatch for $ARCHIVE" >&2
  echo "If you changed LLAMA_BUILD, set LLAMA_SHA256 to the release's sha256." >&2
  exit 1
fi

tar -xzf "$tmp/$ARCHIVE" -C "$tmp"
server="$(find "$tmp" -maxdepth 3 -type f -name llama-server -print -quit)"
if [ -z "$server" ]; then
  echo "llama-server not found in archive" >&2
  exit 1
fi

rm -rf "$DEST"
mv "$(dirname "$server")" "$DEST"

cat > "$WRAPPER" <<EOF
#!/bin/sh
set -eu
SELF=\$(readlink -f "\$0")
DATA=\$(dirname "\$(dirname "\$SELF")")
DIR="\$DATA/llama/${LLAMA_BUILD}"
exec env LD_LIBRARY_PATH="\$DIR\${LD_LIBRARY_PATH:+:\$LD_LIBRARY_PATH}" "\$DIR/llama-server" "\$@"
EOF
chmod 0755 "$WRAPPER"

"$WRAPPER" --version | head -1
echo "installed $WRAPPER"
