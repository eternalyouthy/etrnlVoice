# etrnlVoice

Minimalist, fully offline voice dictation for Windows. Hold `Ctrl + Space`, speak, release — clean text is pasted directly where your cursor is.

## Features

- **Global hotkey (`Ctrl + Space`)** with `Hold` (default) or `Toggle` mode (`Esc` cancels). Suppresses `Space` during the chord so IDE autocomplete and IME shortcuts do not misfire.
- **Native floating dictation pill** (Win32 + `tiny-skia`) styled after Wispr Flow: live 9-band voice waveform, zero focus theft (`WS_EX_NOACTIVATE`), DPI-aware multi-monitor placement, and 0% CPU usage when idle.
- **Compact horizontal UI** (lazy Tauri v2 + WebView2): stays landscape, opens only when launched or clicked from the tray, and destroys its WebView2 window on close so background UI memory drops to 0 MB.
- **Fast local speech recognition** via vendored [tinyasr](https://github.com/dkaraush/tinyasr) (`en-ru-uk` quantized INT4 model + Silero VAD + `tinylid` auto language detection). Supports English, Russian, and Ukrainian, with streaming decode and active-window context biasing.
- **Local speech cleanup** via [Spokenly Cleanup 1](https://huggingface.co/spokenly/cleanup-1-gguf) (`llama-server` Vulkan build) with **GPU (default) / CPU** toggle and strict safety checks:
  - Falls back to the raw transcript on timeout, crash, truncation, aggressive deletion, dropped numbers/links/negations, or unexpected expansion.
  - Never censors profanity.
  - Automatically skipped for Ukrainian (`Cleanup is not supported for Ukrainian`).
  - Not launched at all when cleanup is turned off.
- **Privacy by design:** audio and dictated text are never written to disk or logged. Clipboard writes exclude Windows clipboard history and restore the previous clipboard after paste.

## Quick Start

### 1. Download models and runtime (~710 MB)

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\download-models.ps1 -Scope all
```

Files are placed in `models/` and `bin/` (both git-ignored) with SHA256 verification.

### 2. Configure (optional)

```powershell
Copy-Item .env.example .env
```

All settings in `.env` have safe defaults (`ETRNL_DEFAULT_LANG=auto`, `ETRNL_ASR_THREADS=8`, `ETRNL_LLAMA_GPU_LAYERS=99`, `ETRNL_HOTKEY_MODE=hold`, `ETRNL_CLEANUP_ENABLED=true`). Local API keys for `llama-server` are generated randomly in memory on every start.

### 3. Build

Requirements: Rust stable (`>= 1.85`, MSVC toolchain), Node.js, Windows 11 (WebView2 is built in).

```powershell
npm --prefix ui install
npm --prefix ui run build
cargo build --release --workspace
```

### 4. Run

```powershell
.\target\release\etrnl-voice.exe
```

Use `--minimized` to start directly in the system tray with zero WebView2 memory.

## Workspace Layout

- `crates/etrnl-core` — core Rust engine (hotkey hook, lock-free audio capture, streaming TinyASR, `llama-server` supervisor with Win32 Job Object, cleanup safety gate, clipboard paste, native Win32/`tiny-skia` overlay)
- `crates/asr-cli` — standalone CLI for WAV transcription, thread benchmarking, and live microphone testing
- `src-tauri` — Tauri v2 desktop wrapper, system tray, and lazy window lifecycle
- `ui` — compact horizontal dark minimalist interface (Vite + TypeScript + CSS)
- `vendor/tinyasr` — vendored source of `tinyasr` (commit `c2e03f26442ab2e4b9e14c3919a85eede2f86d84`)
- `scripts/download-models.ps1` — downloads and verifies models and `llama-server`

## Known Limitations

- Windows prevents non-elevated apps from sending `Ctrl + V` into windows running as Administrator. In that case, etrnlVoice copies the text to the clipboard and shows `Copied (admin window)` on the pill.
- Spokenly Cleanup 1 does not support Ukrainian; Ukrainian dictation works in raw mode.

## License

MIT License — see [`LICENSE`](LICENSE). Third-party licenses are listed in [`THIRD_PARTY_LICENSES/README.md`](THIRD_PARTY_LICENSES/README.md).
