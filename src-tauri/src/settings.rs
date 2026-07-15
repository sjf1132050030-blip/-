use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub save_dir: String,
    pub fps: u32,
    pub quality: String, // low | medium | high
    pub resolution: String, // auto | 720p | 1080p
    pub record_system_audio: bool,
    pub record_microphone: bool,
    pub hotkey_toggle: String,
    pub hotkey_pause: String,
    pub show_countdown: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        let save_dir = default_save_dir().to_string_lossy().to_string();
        Self {
            save_dir,
            fps: 30,
            quality: "medium".into(),
            resolution: "auto".into(),
            record_system_audio: true,
            record_microphone: true,
            hotkey_toggle: "F9".into(),
            hotkey_pause: "F10".into(),
            show_countdown: true,
        }
    }
}

pub fn default_save_dir() -> PathBuf {
    let base = dirs::video_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("轻录屏")
}

pub fn settings_path() -> PathBuf {
    let dir = dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("evscreen");
    let _ = fs::create_dir_all(&dir);
    dir.join("settings.json")
}

pub fn load_settings() -> AppSettings {
    let path = settings_path();
    if let Ok(text) = fs::read_to_string(&path) {
        if let Ok(s) = serde_json::from_str::<AppSettings>(&text) {
            return s;
        }
    }
    let s = AppSettings::default();
    let _ = save_settings(&s);
    s
}

pub fn save_settings(settings: &AppSettings) -> Result<(), String> {
    let path = settings_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    fs::write(path, text).map_err(|e| e.to_string())?;
    let _ = fs::create_dir_all(&settings.save_dir);
    Ok(())
}

impl AppSettings {
    pub fn video_crf(&self) -> u32 {
        match self.quality.as_str() {
            "low" => 28,
            "high" => 18,
            _ => 23,
        }
    }

    pub fn video_bitrate(&self) -> &'static str {
        match self.quality.as_str() {
            "low" => "2000k",
            "high" => "8000k",
            _ => "4000k",
        }
    }

    pub fn scale_filter(&self) -> Option<String> {
        match self.resolution.as_str() {
            "720p" => Some("scale=-2:720".into()),
            "1080p" => Some("scale=-2:1080".into()),
            _ => None,
        }
    }
}
