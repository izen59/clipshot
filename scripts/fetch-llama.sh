#!/usr/bin/env bash
set -euo pipefail

LLAMA_BUILD="${LLAMA_BUILD:-b12994}"
LLAMA_SHA="${LLAMA_SHA256:-ea00e343f1c68645d38dd42198cecb8139bc48c4c37f4156205cb87ab468b9fb}"
ARCHIVE="llama-${LLAMA_BUILD}-bin-ubuntu-x64.tar.gz"
URL="https://github.com/ggml-org/llama.cpp/releases/download/${LLAMA_BUILD}/${ARCHIVE}"

DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/clipshot"
BIN_DIR="$DATA_DIR/bin"
DEST="$DATA_DIR/llama/${LLAMA_BUILD}"
WRAPPER="$BIN_DIR/llama-server"

mkdir -p "$BIN_DIR" "$DATA_DIR/llama"

if [ -x "$WRAPPER" ] && "$WRAPPER" --version >/dev/null 2>&1 && [ "${LLAMA_FORCE:-0}" != 1 ]; then
  echo "ok      llama-server already present at $WRAPPER"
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
server="$(find "$tmp" -maxdepth 3 -type f -name llama-server | head -1)"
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
