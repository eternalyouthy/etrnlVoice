# typeless

Minimalist, fully offline voice dictation for Windows. Hold `Ctrl + Space` (or your own hotkey), speak, release — clean text is pasted directly where your cursor is.

## Features

- **Global hotkey (`Ctrl + Space`)** with `Hold` (default) or `Toggle` mode (`Esc` cancels). Change it in Settings by pressing the keys you want. The keys of the hotkey are hidden from other apps, so IDE autocomplete and IME shortcuts do not misfire.
- **Native floating dictation overlay** (Win32 + `tiny-skia`): no frame or background, only the voice itself in one of five styles (Wave, Tape, Silhouette, Bars, Beam) while listening, a calm gliding pulse while processing, and an `Inserted` confirmation. It reads how light the screen behind it is (kept in memory only) and picks colors that show on it; frames follow the display refresh, zero focus theft (`WS_EX_NOACTIVATE`), DPI-aware multi-monitor placement, and 0% CPU usage when idle.
- **Minimal dual-theme UI** (lazy Tauri v2 + WebView2): neutral dark/light palette that follows Windows live via `prefers-color-scheme`, bundled offline `Onest` + `Comfortaa` fonts, a hero transcript view with a voice-reactive dot field, settings that slide in over the right side, a custom accent color, a two-color gradient or a gradient that flows between the two (on the pill too), and WebView2 destruction on close so background UI memory drops to 0 MB.
- **Fast local speech recognition** via vendored [tinyasr](https://github.com/dkaraush/tinyasr) (quantized INT4 models + Silero VAD + `tinylid` auto language detection). Streaming decode with active-window context biasing.
- **Languages:** English, Russian, German, French, Spanish and Polish; `Auto` can also recognize Ukrainian. Four recognition models (about 130 MB to download in total) cover them all and come with the setup, so there is nothing to download per language. `Auto` picks the language again from the whole phrase when you stop, preferring Russian and English unless the speech is unmistakably in another language. Models beyond English/Russian load when their language is first spoken.
- **Local speech cleanup** via [Spokenly Cleanup 1](https://huggingface.co/spokenly/cleanup-1-gguf) (`llama-server` Vulkan build) with **GPU (default) / CPU** toggle and strict safety checks:
  - Falls back to the raw transcript on timeout, crash, truncation, aggressive deletion, dropped numbers/links/negations, or unexpected expansion.
  - Never censors profanity.
  - Works best in English; the model also supports Russian, German, French and Spanish, with lower quality. Polish and Ukrainian are not supported, so their text is left as recognized.
  - Not launched at all when cleanup is turned off.
- **Privacy by design:** audio and dictated text are never written to disk or logged. Clipboard writes exclude Windows clipboard history and restore the previous clipboard after paste.

## Quick Start

### 1. Download models and runtime (~810 MB)

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\download-models.ps1 -Scope all
```

Files are placed in `models/` and `bin/` (both git-ignored) with SHA256 verification.

### 2. Configure (optional)

```powershell
Copy-Item .env.example .env
```

All settings in `.env` have safe defaults (`TYPELESS_DEFAULT_LANG=auto`, `TYPELESS_ASR_THREADS=8`, `TYPELESS_LLAMA_GPU_LAYERS=99`, `TYPELESS_HOTKEY_MODE=hold`, `TYPELESS_CLEANUP_ENABLED=true`). Local API keys for `llama-server` are generated randomly in memory on every start.

### 3. Build

Requirements: Rust stable (`>= 1.85`, MSVC toolchain), Node.js, Windows 11 (WebView2 is built in).

```powershell
npm --prefix ui install
npm --prefix ui run build
cargo build --release --workspace
```

### 4. Run

```powershell
.\target\release\typeless-voice.exe
```

Use `--minimized` to start directly in the system tray with zero WebView2 memory.

### 5. Build the installer (optional)

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\build-installer.ps1
```

Makes `target/installer/typeless-<version>-setup.exe`: one small file with the program, `llama-server` and the VC++ runtime inside. The models (about 780 MB, listed in `scripts/models.json`) are downloaded during the installation and checked by SHA256; an interrupted download continues where it stopped. It installs for the current user without admin rights, in two clicks, and starts with Windows unless the switch is turned off. Needs Visual Studio with the C++ tools.

## Workspace Layout

- `crates/typeless-core` — core Rust engine (hotkey hook, lock-free audio capture, streaming TinyASR, `llama-server` supervisor with Win32 Job Object, cleanup safety gate, clipboard paste, native Win32/`tiny-skia` overlay)
- `crates/asr-cli` — standalone CLI for WAV transcription, thread benchmarking, and live microphone testing
- `src-tauri` — Tauri v2 desktop wrapper, system tray, and lazy window lifecycle
- `setup` — the installer and uninstaller window, and the packer that appends the program files to it
- `ui` — minimal dual-theme interface (Vite + TypeScript + plain CSS, bundled offline fonts)
- `vendor/tinyasr` — vendored source of `tinyasr` (commit `c2e03f26442ab2e4b9e14c3919a85eede2f86d84`)
- `scripts/download-models.ps1` — downloads and verifies models and `llama-server`

## Known Limitations

- Windows prevents non-elevated apps from sending `Ctrl + V` into windows running as Administrator. In that case, typeless copies the text to the clipboard and shows `Copied (admin window)` on the pill.
- Spokenly Cleanup 1 does not support Polish or Ukrainian: that text stays raw. Russian, German, French and Spanish are cleaned up with lower quality than English.

## License

MIT License — see [`LICENSE`](LICENSE). Third-party licenses are listed in [`THIRD_PARTY_LICENSES/README.md`](THIRD_PARTY_LICENSES/README.md).
