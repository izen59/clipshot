# Models

Not committed. Fetch them with `scripts/fetch-models.sh` (default: OCR + embedder).

Default model directory: `${XDG_DATA_HOME:-$HOME/.local/share}/clipshot/models`.
Override with `CLIPSHOT_MODEL_DIR` or `scripts/fetch-models.sh --dir PATH`.

Total for OCR + embeddings: **~855 MiB / 896 MB** (30 MB OCR, 310 MB text, 530 MB projector).

| Purpose | File | Size | SHA-256 |
|---|---|---:|---|
| OCR detection | `ocr/det.onnx` | 9,880,512 | `d73e0058b7a8086bbd57f3d10b8bcd4ff95363f67e06e2762b5e814fe9c9410e` |
| OCR recognition | `ocr/rec.onnx` | 21,159,378 | `5435fd747c9e0efe15a96d0b378d5bd157e9492ed8fd80edf08f30d02fa24634` |
| OCR dictionary | `ocr/ppocrv6_dict.txt` | 74,947 | `b5f2bfe2bdd9448429e3e82b51c789775d9b42f2403d082b00662eb77e401c5d` |
| Embedder (Unsloth) | `embed/embeddinggemma-2-Q8_0.gguf` | 309,855,520 | `6f1bd4ac6c5df7444f9cca7ca36cafe6cfa34cd6f49fefb1e0b4be8143aed8bc` |
| Image projector (Unsloth, as downloaded) | `embed/mmproj-embeddinggemma-2-Q8_0.gguf` | 554,821,120 | `90e7b0238009e2954f856f2081dcf7f35af026b64c765e98f4777053e1754460` |
| Same projector after first start (vision-only metadata) | `embed/mmproj-embeddinggemma-2-Q8_0.gguf` | 554,821,120 | `6fa5d0913d818ddb9fb161d81661cdbb783f57f4a64744c4a309244ace65f742` |

Optional VLM models (downloaded by `--vlm`; image actions and search descriptions; ~692 MB) are
kept separate from the embedding projector: `--vlm` writes only under `vlm/` and never replaces
`embed/mmproj-embeddinggemma-2-Q8_0.gguf`.

| Purpose | File | Size | SHA-256 |
|---|---|---:|---|
| Vision-language model | `vlm/VisionPsy2-850M-q5_k_m-imat.gguf` | 577,999,072 | `daf295e7eddfa602a4347d0bd37ea15db8ad31b92db1201545dde3701a9b0d32` |
| VLM projector | `vlm/mmproj-VisionPsy2-850M-q8.gguf` | 113,564,288 | `fb80f1cd24bc14b359cc19e5507bcd27b002b52bf82efe9e2810fed435cbc5d8` |

Both text weights and projector are Unsloth. Unsloth’s projector is `gemma4v`, projection_dim
512, and works with the Unsloth text Q8. The current official ggml-org `main` projector is a
mis-uploaded `qwen3vl_merger` with projection_dim 1024 and must not be used. The old official
revision `bfcd298762` also works, but Unsloth is the consistent source. EmbeddingGemma-2 is
multilingual (100+ languages, with uneven quality); its fixed task prefixes are English
instructions, not a restriction on the content language.

On first server start the app flips `clip.has_audio_encoder` to false in place
(`src/mmproj.rs`), so llama.cpp does not load the unused 328 MB audio encoder. The file keeps
its audio tensors on disk and its size does not change; only loading is skipped. That is why
`scripts/fetch-models.sh` accepts both the original and the patched SHA-256 above. The app does
not use audio; video has no separate encoder (frames go through the vision encoder).

Licenses: PP-OCRv6 and EmbeddingGemma-2 are Apache-2.0; VisionPsy2 is Apache-2.0.
