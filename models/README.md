# Models

Not committed. Fetch them with `scripts/fetch-models.sh` (default: OCR + embedder).

| Purpose | File | Size | SHA-256 |
|---|---|---:|---|
| OCR detection | `ocr/det.onnx` | 9,880,512 | `d73e0058b7a8086bbd57f3d10b8bcd4ff95363f67e06e2762b5e814fe9c9410e` |
| OCR recognition | `ocr/rec.onnx` | 21,159,378 | `5435fd747c9e0efe15a96d0b378d5bd157e9492ed8fd80edf08f30d02fa24634` |
| OCR dictionary | `ocr/ppocrv6_dict.txt` | 74,947 | `b5f2bfe2bdd9448429e3e82b51c789775d9b42f2403d082b00662eb77e401c5d` |
| Embedder (Unsloth) | `embed/embeddinggemma-2-Q8_0.gguf` | 309,855,520 | `6f1bd4ac6c5df7444f9cca7ca36cafe6cfa34cd6f49fefb1e0b4be8143aed8bc` |
| Image projector (official, pinned `bfcd298762`) | `embed/mmproj-embeddinggemma-2-Q8_0.gguf` | 554,821,024 | `c4a8a52691ecef40618438928bdf9e68379b854e24166f292592353db0aab64f` |

Deferred VLM (`--vlm`, not part of v1):

| Purpose | File | Size | SHA-256 |
|---|---|---:|---|
| Table VLM | `vlm/VisionPsy2-850M-q5_k_m-imat.gguf` | 577,999,072 | `daf295e7eddfa602a4347d0bd37ea15db8ad31b92db1201545dde3701a9b0d32` |
| VLM projector | `vlm/mmproj-VisionPsy2-850M-q8.gguf` | 113,564,288 | `fb80f1cd24bc14b359cc19e5507bcd27b002b52bf82efe9e2810fed435cbc5d8` |

Default model directory: `${XDG_DATA_HOME:-$HOME/.local/share}/clipshot/models`.
Override with `CLIPSHOT_MODEL_DIR` or `scripts/fetch-models.sh --dir PATH`.

Licenses: PP-OCRv6 and EmbeddingGemma-2 are Apache-2.0; VisionPsy2 is Apache-2.0.

The text weights are from Unsloth. The projector is a separate file pinned to official ggml-org
HF revision `bfcd298762`. Unsloth’s projector and the newer official `main` upload both report
`n_embd=1024` against the 512-d text GGUF and are rejected by llama.cpp. The pinned official
projector has the correct dimension and works with the Unsloth text model. Do not move this URL
back to `main`.
