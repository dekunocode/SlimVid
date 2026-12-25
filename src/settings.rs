use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::compress::Preset;
use crate::core::gpu::VideoEncoder;
use crate::ui::theme::ThemeMode;

pub const DEFAULT_WINDOW_WIDTH: f32 = 560.0;
pub const DEFAULT_WINDOW_HEIGHT: f32 = 420.0;
pub const MIN_WINDOW_WIDTH: f32 = 480.0;
pub const MIN_WINDOW_HEIGHT: f32 = 380.0;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AppSettings {
    pub theme: ThemeMode,
    pub preset: Preset,
    pub cached_encoder: Option<VideoEncoder>,
    pub cached_ffmpeg_path: Option<String>,
    pub custom_ffmpeg_dir: Option<String>,
    pub auto_check_updates: bool,
    pub last_update_check_epoch: u64,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Dark,
            preset: Preset::Balanced,
            cached_encoder: None,
            cached_ffmpeg_path: None,
            custom_ffmpeg_dir: None,
            auto_check_updates: true,
            last_update_check_epoch: 0,
        }
    }
}

pub fn default_settings_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("SlimVid").join("settings.json")
}

pub fn load_settings_from(path: &Path) -> AppSettings {
    let Ok(raw) = fs::read_to_string(path) else {
        return AppSettings::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn save_settings_to(path: &Path, settings: &AppSettings) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create settings dir: {e}"))?;
    }
    let json = serde_json::to_string_pretty(settings)
        .map_err(|e| format!("Failed to serialize settings: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json).map_err(|e| format!("Failed to write temp settings: {e}"))?;
    fs::rename(&tmp, path).or_else(|_| {
        let _ = fs::remove_file(path);
        fs::rename(&tmp, path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("Failed to commit settings: {e}")
        })
    })
}

pub fn load_settings() -> AppSettings {
    load_settings_from(&default_settings_path())
}

pub fn save_settings(settings: &AppSettings) {
    let _ = save_settings_to(&default_settings_path(), settings);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_and_invalid_fallback() {
        let dir = std::env::temp_dir().join(format!("slimvid_settings_test_{}", std::process::id()));
        let path = dir.join("settings.json");

        let s = AppSettings {
            theme: ThemeMode::Light,
            preset: Preset::Under10MB,
            cached_encoder: Some(VideoEncoder::Nvenc),
            cached_ffmpeg_path: Some(r"C:\ffmpeg\bin\ffmpeg.exe".into()),
            custom_ffmpeg_dir: Some(r"C:\ffmpeg\bin".into()),
            auto_check_updates: false,
            last_update_check_epoch: 1_750_000_000,
        };
        save_settings_to(&path, &s).unwrap();
        assert_eq!(load_settings_from(&path), s);

        // Backward compatibility: legacy settings without updater fields load defaults.
        let legacy_json = r#"{"theme":"light","preset":"under_10mb"}"#;
        fs::write(&path, legacy_json).unwrap();
        let legacy = load_settings_from(&path);
        assert_eq!(legacy.theme, ThemeMode::Light);
        assert_eq!(legacy.preset, Preset::Under10MB);
        assert!(legacy.auto_check_updates);
        assert_eq!(legacy.last_update_check_epoch, 0);

        fs::write(&path, "{broken json").unwrap();
        assert_eq!(load_settings_from(&path), AppSettings::default());

        let _ = fs::remove_dir_all(&dir);
    }
}
