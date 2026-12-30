use std::env;
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};

use crate::autostart;
use crate::hotkey::Hotkey;
use crate::state::{
    AccentMode, CleanupCompute, DEFAULT_ACCENT_HUE, DEFAULT_ACCENT_HUE2, HotkeyMode,
    LanguageSetting, OverlayPosition, OverlayStyle, UserSettings,
};

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub models_dir: PathBuf,
    pub asr_model_path: PathBuf,
    pub vad_model_path: PathBuf,
    pub lid_model_path: PathBuf,
    pub cleanup_model_path: PathBuf,
    pub llama_bin_path: PathBuf,
    pub asr_threads: usize,
    pub gpu_layers: u32,
    pub llama_ctx: u32,
    pub cleanup_timeout_ms: u64,
    pub llama_host: IpAddr,
    pub llama_port: u16,
    pub custom_words: Vec<String>,
    pub default_settings: UserSettings,
    pub settings_path: PathBuf,
}

fn find_root_dir() -> PathBuf {
    let mut candidates = Vec::new();
    if let Ok(exe) = env::current_exe() {
        let mut dir = exe.parent().map(Path::to_path_buf);
        for _ in 0..4 {
            if let Some(d) = dir {
                candidates.push(d.clone());
                dir = d.parent().map(Path::to_path_buf);
            }
        }
    }
    if let Ok(cwd) = env::current_dir() {
        candidates.push(cwd.clone());
        if let Some(parent) = cwd.parent() {
            candidates.push(parent.to_path_buf());
        }
    }

    for c in &candidates {
        if c.join("models").join("en-ru-uk.tzf").is_file() || c.join(".env").is_file() {
            return c.clone();
        }
    }

    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn resolve_path(base: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() { p } else { base.join(p) }
}

fn env_str(key: &str, default: &str) -> String {
    env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn env_bool(key: &str, default: bool) -> bool {
    match env::var(key).ok().as_deref().map(|s| s.trim().to_ascii_lowercase()) {
        Some(ref s) if matches!(s.as_str(), "1" | "true" | "yes" | "on") => true,
        Some(ref s) if matches!(s.as_str(), "0" | "false" | "no" | "off") => false,
        _ => default,
    }
}

fn env_usize(key: &str, default: usize) -> usize {
    env::var(key)
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|&v| v >= 1)
        .unwrap_or(default)
}

fn env_u32(key: &str, default: u32) -> u32 {
    env::var(key)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(default)
}

fn env_u64(key: &str, default: u64) -> u64 {
    env::var(key)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&v| v >= 100)
        .unwrap_or(default)
}

fn env_u16(key: &str, default: u16) -> u16 {
    env::var(key)
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .unwrap_or(default)
}

/// Dictated text must not leave this computer, so no other address is accepted.
fn loopback_or_default(host: &str) -> IpAddr {
    host.parse().ok().filter(IpAddr::is_loopback).unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

/// The program was called etrnlVoice before 1.1.1; its settings are taken over once.
fn adopt_old_settings(old: &Path, new: &Path) {
    if new.exists() || !old.is_file() {
        return;
    }
    if let Some(dir) = new.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::copy(old, new);
}

fn default_settings_path() -> PathBuf {
    let base = env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let path = base.join("sayType").join("settings.json");
    adopt_old_settings(&base.join("etrnlVoice").join("settings.json"), &path);
    path
}

impl RuntimeConfig {
    pub fn load() -> Self {
        let root = find_root_dir();
        let env_file = root.join(".env");
        if env_file.is_file() {
            let _ = dotenvy::from_path(&env_file);
        } else {
            let _ = dotenvy::dotenv();
        }

        let models_dir = resolve_path(&root, &env_str("SAYTYPE_MODELS_DIR", "./models"));
        let asr_model_path = models_dir.join(env_str("SAYTYPE_ASR_MODEL", "en-ru-uk.tzf"));
        let vad_model_path = models_dir.join(env_str("SAYTYPE_VAD_MODEL", "silero_vad.onnx"));
        let lid_model_path = models_dir.join(env_str("SAYTYPE_LID_MODEL", "tinylid.bin"));
        let cleanup_model_path =
            models_dir.join(env_str("SAYTYPE_CLEANUP_MODEL", "cleanup-1-q8_0.gguf"));
        let llama_bin_path =
            resolve_path(&root, &env_str("SAYTYPE_LLAMA_BIN", "./bin/llama-server.exe"));

        let gpu_layers = env_u32("SAYTYPE_LLAMA_GPU_LAYERS", 99);
        let cleanup_compute = if gpu_layers == 0 {
            CleanupCompute::Cpu
        } else {
            CleanupCompute::Gpu
        };

        let default_settings = UserSettings {
            microphone: None,
            language: LanguageSetting::from_env(&env_str("SAYTYPE_DEFAULT_LANG", "auto")),
            cleanup_enabled: env_bool("SAYTYPE_CLEANUP_ENABLED", true),
            cleanup_compute,
            hotkey: Hotkey::default(),
            hotkey_mode: HotkeyMode::from_env(&env_str("SAYTYPE_HOTKEY_MODE", "hold")),
            overlay_position: OverlayPosition::from_env(&env_str("SAYTYPE_OVERLAY_POSITION", "bottom")),
            launch_on_startup: autostart::is_enabled(),
            accent_hue: DEFAULT_ACCENT_HUE,
            accent_hue2: DEFAULT_ACCENT_HUE2,
            accent_mode: AccentMode::Solid,
            overlay_style: OverlayStyle::default(),
        };

        Self {
            models_dir,
            asr_model_path,
            vad_model_path,
            lid_model_path,
            cleanup_model_path,
            llama_bin_path,
            asr_threads: env_usize("SAYTYPE_ASR_THREADS", 8).clamp(1, 32),
            gpu_layers,
            llama_ctx: env_u32("SAYTYPE_LLAMA_CTX", 4096).clamp(512, 4096),
            cleanup_timeout_ms: env_u64("SAYTYPE_CLEANUP_TIMEOUT_MS", 3000),
            llama_host: loopback_or_default(&env_str("SAYTYPE_LLAMA_HOST", "127.0.0.1")),
            llama_port: env_u16("SAYTYPE_LLAMA_PORT", 0),
            custom_words: env::var("SAYTYPE_CUSTOM_WORDS")
                .ok()
                .map(|raw| {
                    raw.split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            default_settings,
            settings_path: default_settings_path(),
        }
    }

    pub fn load_user_settings(&self) -> UserSettings {
        let mut settings = fs::read_to_string(&self.settings_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<UserSettings>(&raw).ok())
            .unwrap_or_else(|| self.default_settings.clone());
        settings.launch_on_startup = autostart::is_enabled();
        if !settings.hotkey.is_valid() {
            settings.hotkey = Hotkey::default();
        }
        settings
    }

    pub fn save_user_settings(&self, settings: &UserSettings) -> Result<(), String> {
        if let Some(parent) = self.settings_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating settings directory: {e}"))?;
        }
        let json = serde_json::to_string_pretty(settings)
            .map_err(|e| format!("Failed serializing settings: {e}"))?;
        // Replaced as a whole: a process that ends halfway must not leave half a file.
        let draft = self.settings_path.with_extension("json.new");
        fs::write(&draft, json)
            .and_then(|()| fs::rename(&draft, &self.settings_path))
            .map_err(|e| format!("Failed writing settings file: {e}"))
    }

    pub fn models_present(&self) -> bool {
        self.asr_model_path.is_file() && self.vad_model_path.is_file()
    }

    pub fn llama_present(&self) -> bool {
        self.llama_bin_path.is_file() && self.cleanup_model_path.is_file()
    }
}
