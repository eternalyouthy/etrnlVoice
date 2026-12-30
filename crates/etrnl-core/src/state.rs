use serde::{Deserialize, Serialize};

use crate::hotkey::Hotkey;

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
    /// Also what a saved "uk" from older versions becomes.
    #[serde(alias = "uk")]
    Auto,
    Ru,
    En,
    De,
    Fr,
    Es,
    Pl,
}

impl LanguageSetting {
    pub fn from_env(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "ru" => Self::Ru,
            "en" => Self::En,
            "de" => Self::De,
            "fr" => Self::Fr,
            "es" => Self::Es,
            "pl" => Self::Pl,
            _ => Self::Auto,
        }
    }

    pub fn as_fixed_code(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Ru => Some("ru"),
            Self::En => Some("en"),
            Self::De => Some("de"),
            Self::Fr => Some("fr"),
            Self::Es => Some("es"),
            Self::Pl => Some("pl"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserSettings {
    pub microphone: Option<String>,
    pub language: LanguageSetting,
    pub cleanup_enabled: bool,
    pub cleanup_compute: CleanupCompute,
    #[serde(default)]
    pub hotkey: Hotkey,
    pub hotkey_mode: HotkeyMode,
    pub overlay_position: OverlayPosition,
    pub launch_on_startup: bool,
    /// Hue (0-359) of everything colored, in the window and on the pill.
    #[serde(default = "default_accent_hue")]
    pub accent_hue: u16,
    /// The other end of a gradient.
    #[serde(default = "default_accent_hue2")]
    pub accent_hue2: u16,
    #[serde(default)]
    pub accent_mode: AccentMode,
    #[serde(default)]
    pub overlay_style: OverlayStyle,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccentMode {
    #[default]
    Solid,
    /// From one hue to the other, left to right.
    Gradient,
    /// The same gradient, travelling.
    Flow,
}

/// How the voice is drawn while dictating.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayStyle {
    #[default]
    Wave,
    Tape,
    Silhouette,
    Bars,
    Beam,
}

/// The brand blue, the same as on the app icon.
pub const DEFAULT_ACCENT_HUE: u16 = 232;
/// Violet, a gentle gradient away from the blue.
pub const DEFAULT_ACCENT_HUE2: u16 = 287;

fn default_accent_hue2() -> u16 {
    DEFAULT_ACCENT_HUE2
}

fn default_accent_hue() -> u16 {
    DEFAULT_ACCENT_HUE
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
pub struct HotkeyChoice {
    /// Names of the keys pressed so far.
    pub keys: Vec<String>,
    /// These keys cannot be a hotkey.
    pub refused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSnapshot {
    pub state: AppState,
    pub asr_ready: bool,
    pub cleanup_status: CleanupServerStatus,
    pub mic_test_active: bool,
    pub notice: Option<String>,
    pub settings: UserSettings,
    /// Names of the keys of the current hotkey.
    pub hotkey_keys: Vec<String>,
    /// Set while a new hotkey is being chosen.
    pub hotkey_choice: Option<HotkeyChoice>,
    pub microphones: Vec<String>,
    pub default_microphone: Option<String>,
    pub last_dictation: Option<DictationRecord>,
    pub asr_threads: usize,
    pub models_found: bool,
    pub llama_found: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_saved_before_colors_still_load() {
        let old = r#"{"microphone":null,"language":"ru","cleanup_enabled":true,"cleanup_compute":"gpu",
            "hotkey_mode":"hold","overlay_position":"top","launch_on_startup":false}"#;
        let s: UserSettings = serde_json::from_str(old).unwrap();
        assert_eq!((s.accent_hue, s.accent_mode), (DEFAULT_ACCENT_HUE, AccentMode::Solid));
        assert_eq!((s.overlay_position, s.overlay_style), (OverlayPosition::Top, OverlayStyle::Wave));
    }

    #[test]
    fn saved_ukrainian_setting_becomes_auto() {
        let lang: LanguageSetting = serde_json::from_str("\"uk\"").unwrap();
        assert_eq!(lang, LanguageSetting::Auto);
        assert_eq!(serde_json::to_string(&lang).unwrap(), "\"auto\"");
    }
}
