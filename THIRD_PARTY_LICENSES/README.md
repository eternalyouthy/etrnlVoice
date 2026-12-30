# Third-Party Licenses

etrnlVoice uses the following open-source components and models:

| Component | Purpose | License | Location / Source |
|---|---|---|---|
| `tinyasr` | On-device ASR & language identification (commit `c2e03f26442ab2e4b9e14c3919a85eede2f86d84`) | Apache-2.0 | [`vendor/tinyasr/LICENSE`](../vendor/tinyasr/LICENSE) / https://github.com/dkaraush/tinyasr |
| `en-ru-uk.tzf` & `tinylid.bin` | Quantized speech recognition and LID models | Apache-2.0 | https://github.com/dkaraush/tinyasr |
| `silero_vad.onnx` | Voice Activity Detection | MIT | https://github.com/snakers4/silero-vad |
| `cleanup-1-q8_0.gguf` | Local speech cleanup model (Spokenly Cleanup 1) | Apache-2.0 | https://huggingface.co/spokenly/cleanup-1-gguf |
| `llama-server` (`llama.cpp` `b13805`) | Local GGUF inference runtime (Vulkan) | MIT | https://github.com/ggml-org/llama.cpp |
| `Onest` (weights 400, 500, 600) | Bundled UI and dictation pill typeface (Latin + Cyrillic incl. Ukrainian) | SIL OFL 1.1 | [`OFL-1.1.txt`](OFL-1.1.txt) / https://github.com/googlefonts/onest |
| `Comfortaa` (weight 700) | Bundled wordmark typeface (`etrnlVoice`) | SIL OFL 1.1 | [`OFL-1.1.txt`](OFL-1.1.txt) / https://github.com/alexeiva/comfortaa |

No GPL-licensed code is copied into this repository.
