use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppState {
    Idle,
    Recording,
    Recognizing,
    Cleaning,
    Inserting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupServerStatus {
    Disabled,
    Starting,
    WarmingUp,
    Ready,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyMode {
    Hold,
    Toggle,
}

impl HotkeyMode {
    pub fn from_env(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "toggle" => Self::Toggle,
            _ => Self::Hold,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayPosition {
    Bottom,
    Top,
}

impl OverlayPosition {
    pub fn from_env(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "top" => Self::Top,
            _ => Self::Bottom,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupCompute {
    Gpu,
    Cpu,
}

impl CleanupCompute {
    pub fn gpu_layers(self, configured_gpu_layers: u32) -> u32 {
        match self {
            Self::Gpu => {
                if configured_gpu_layers == 0 {
                    99
                } else {
                    configured_gpu_layers
                }
            }
            Self::Cpu => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanguageSetting {
    Auto,
    Ru,
    En,
    Uk,
}

impl LanguageSetting {
    pub fn from_env(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "ru" => Self::Ru,
            "en" => Self::En,
            "uk" => Self::Uk,
            _ => Self::Auto,
        }
    }

    pub fn as_fixed_code(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Ru => Some("ru"),
            Self::En => Some("en"),
            Self::Uk => Some("uk"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserSettings {
    pub microphone: Option<String>,
    pub language: LanguageSetting,
    pub cleanup_enabled: bool,
    pub cleanup_compute: CleanupCompute,
    pub hotkey_mode: HotkeyMode,
    pub overlay_position: OverlayPosition,
    pub launch_on_startup: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DictationRecord {
    pub raw: String,
    pub cleaned: String,
    pub final_text: String,
    pub language: String,
    pub cleanup_applied: bool,
    pub cleanup_note: Option<String>,
    pub insert_note: Option<String>,
    pub audio_ms: u64,
    pub lid_ms: u64,
    pub asr_ms: u64,
    pub cleanup_ms: u64,
    pub insert_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSnapshot {
    pub state: AppState,
    pub asr_ready: bool,
    pub cleanup_status: CleanupServerStatus,
    pub mic_test_active: bool,
    pub notice: Option<String>,
    pub settings: UserSettings,
    pub microphones: Vec<String>,
    pub default_microphone: Option<String>,
    pub last_dictation: Option<DictationRecord>,
    pub asr_threads: usize,
    pub models_found: bool,
    pub llama_found: bool,
}
