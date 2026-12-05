#!/usr/bin/env bash
set -euo pipefail

MODEL_DIR="${CLIPSHOT_MODEL_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/clipshot/models}"

# PP-OCRv6 small det + rec, official PaddlePaddle ONNX exports.
DET_URL="https://huggingface.co/PaddlePaddle/PP-OCRv6_small_det_onnx/resolve/main/inference.onnx"
DET_SHA="d73e0058b7a8086bbd57f3d10b8bcd4ff95363f67e06e2762b5e814fe9c9410e"
REC_URL="https://huggingface.co/PaddlePaddle/PP-OCRv6_small_rec_onnx/resolve/main/inference.onnx"
REC_SHA="5435fd747c9e0efe15a96d0b378d5bd157e9492ed8fd80edf08f30d02fa24634"
DICT_URL="https://raw.githubusercontent.com/PaddlePaddle/PaddleOCR/main/ppocr/utils/dict/ppocrv6_dict.txt"
DICT_SHA="b5f2bfe2bdd9448429e3e82b51c789775d9b42f2403d082b00662eb77e401c5d"

EMBED_URL="https://huggingface.co/unsloth/embeddinggemma-2-GGUF/resolve/main/embeddinggemma-2-Q8_0.gguf"
EMBED_SHA="6f1bd4ac6c5df7444f9cca7ca36cafe6cfa34cd6f49fefb1e0b4be8143aed8bc"
MMPROJ_URL="https://huggingface.co/unsloth/embeddinggemma-2-GGUF/resolve/main/mmproj-Q8_0.gguf"
# Both text and projector are Unsloth. The current official ggml-org "main" projector is a
# qwen3vl_merger upload (projection_dim 1024) and does not belong to this model.
MMPROJ_SHA="90e7b0238009e2954f856f2081dcf7f35af026b64c765e98f4777053e1754460"
# clipshot flips clip.has_audio_encoder to false once so llama.cpp does not load
# the unused 328 MB audio encoder. Accept the original or that patched file.
MMPROJ_PATCHED_SHA="6fa5d0913d818ddb9fb161d81661cdbb783f57f4a64744c4a309244ace65f742"

VLM_URL="https://huggingface.co/qvac/VisionPsy2-850M-GGUF/resolve/main/VisionPsy2-850M-q5_k_m-imat.gguf"
VLM_SHA="daf295e7eddfa602a4347d0bd37ea15db8ad31b92db1201545dde3701a9b0d32"
VLM_MMPROJ_URL="https://huggingface.co/qvac/VisionPsy2-850M-GGUF/resolve/main/mmproj-VisionPsy2-850M-q8.gguf"
VLM_MMPROJ_SHA="fb80f1cd24bc14b359cc19e5507bcd27b002b52bf82efe9e2810fed435cbc5d8"

want_ocr=1
want_embed=1
want_vlm=0

while [ $# -gt 0 ]; do
  case "$1" in
    --ocr) want_ocr=1; want_embed=0; want_vlm=0 ;;
    --embed) want_ocr=0; want_embed=1; want_vlm=0 ;;
    --vlm) want_ocr=0; want_embed=0; want_vlm=1 ;;
    --all) want_ocr=1; want_embed=1; want_vlm=1 ;;
    --dir)
      shift
      [ $# -gt 0 ] || { echo "--dir needs a path" >&2; exit 1; }
      MODEL_DIR="$1"
      ;;
    -h|--help)
      cat <<EOF
Usage: $0 [--ocr|--embed|--vlm|--all] [--dir PATH]

Default: OCR (PP-OCRv6 small det+rec) and the embedder.
--vlm downloads the deferred VisionPsy2 850M table model.
Destination: $MODEL_DIR
EOF
      exit 0
      ;;
    *)
      echo "unknown argument: $1" >&2
      exit 1
      ;;
  esac
  shift
done

command -v curl >/dev/null || { echo "curl is required" >&2; exit 1; }
command -v sha256sum >/dev/null || { echo "sha256sum is required" >&2; exit 1; }

mkdir -p "$MODEL_DIR/ocr" "$MODEL_DIR/embed" "$MODEL_DIR/vlm"

check() {
  local path=$1 sha=$2
  [ -f "$path" ] && printf '%s  %s\n' "$sha" "$path" | sha256sum -c --status
}

check_any() {
  local path=$1
  shift
  local sha
  for sha in "$@"; do
    check "$path" "$sha" && return 0
  done
  return 1
}

fetch() {
  local url=$1 path=$2 sha=$3 label=$4

  if check "$path" "$sha"; then
    echo "ok      $label"
    return
  fi

  echo "fetch   $label"
  curl --fail --location --retry 3 --progress-bar "$url" -o "$path.part"
  if ! printf '%s  %s\n' "$sha" "$path.part" | sha256sum -c --status; then
    rm -f "$path.part"
    echo "checksum mismatch: $label" >&2
    exit 1
  fi
  mv "$path.part" "$path"
}

if [ "$want_ocr" = 1 ]; then
  fetch "$DET_URL" "$MODEL_DIR/ocr/det.onnx" "$DET_SHA" "PP-OCRv6 small det"
  fetch "$REC_URL" "$MODEL_DIR/ocr/rec.onnx" "$REC_SHA" "PP-OCRv6 small rec"
  fetch "$DICT_URL" "$MODEL_DIR/ocr/ppocrv6_dict.txt" "$DICT_SHA" "PP-OCRv6 dict"
fi

if [ "$want_embed" = 1 ]; then
  fetch "$EMBED_URL" "$MODEL_DIR/embed/embeddinggemma-2-Q8_0.gguf" "$EMBED_SHA" "EmbeddingGemma-2 Q8"
  mmproj="$MODEL_DIR/embed/mmproj-embeddinggemma-2-Q8_0.gguf"
  if check_any "$mmproj" "$MMPROJ_SHA" "$MMPROJ_PATCHED_SHA"; then
    echo "ok      EmbeddingGemma-2 mmproj Q8"
  else
    fetch "$MMPROJ_URL" "$mmproj" "$MMPROJ_SHA" "EmbeddingGemma-2 mmproj Q8"
  fi
fi

if [ "$want_vlm" = 1 ]; then
  fetch "$VLM_URL" "$MODEL_DIR/vlm/VisionPsy2-850M-q5_k_m-imat.gguf" "$VLM_SHA" "VisionPsy2 850M q5_k_m-imat"
  fetch "$VLM_MMPROJ_URL" "$MODEL_DIR/vlm/mmproj-VisionPsy2-850M-q8.gguf" "$VLM_MMPROJ_SHA" "VisionPsy2 850M mmproj"
fi

echo
echo "Models ready in: $MODEL_DIR"
du -sh "$MODEL_DIR" 2>/dev/null || true
echo "Run 'cargo run --features gui -- --doctor' to verify."
