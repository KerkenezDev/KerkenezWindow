use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub edge_trigger_px: i32,
    pub default_frame_ratio: f32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            edge_trigger_px: 8,
            default_frame_ratio: 0.78,
        }
    }
}

impl AppConfig {
    pub fn data_dir() -> PathBuf {
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(local_app_data).join("KerkenezWindow");
        }
        PathBuf::from(".").join(".kerkenez_state")
    }

    pub fn load() -> Self {
        let path = Self::data_dir().join("config.json");
        if let Ok(text) = fs::read_to_string(path) {
            if let Ok(cfg) = serde_json::from_str::<AppConfig>(&text) {
                return cfg;
            }
        }
        Self::default()
    }
}
