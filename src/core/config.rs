use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CursorBridgeConfig {
    pub enabled: bool,
    pub max_edge_gap_mm: f64,
    pub raycast_fallback: bool,
    pub raycast_max_angle_deg: f64,
    pub corner_deadzone_px: i32,
    pub pause_in_fullscreen: bool,
    pub bridge_while_dragging: bool,
    pub speed_scaling: bool,
    pub desk_json_path_override: Option<String>,
    pub kerkenez_desk_exe_override: Option<String>,
}

impl Default for CursorBridgeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_edge_gap_mm: 80.0,
            raycast_fallback: true,
            raycast_max_angle_deg: 35.0,
            corner_deadzone_px: 24,
            pause_in_fullscreen: true,
            bridge_while_dragging: false,
            speed_scaling: false,
            desk_json_path_override: None,
            kerkenez_desk_exe_override: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub edge_trigger_px: i32,
    pub default_frame_ratio: f32,
    pub show_tray_icon: bool,
    pub cursor_bridge: CursorBridgeConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            edge_trigger_px: 8,
            default_frame_ratio: 0.78,
            show_tray_icon: true,
            cursor_bridge: CursorBridgeConfig::default(),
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

    pub fn config_path() -> PathBuf {
        Self::data_dir().join("config.json")
    }

    pub fn load() -> Self {
        Self::load_from_path(&Self::config_path())
    }

    pub fn load_from_path(path: &Path) -> Self {
        if let Ok(text) = fs::read_to_string(path) {
            if let Ok(cfg) = serde_json::from_str::<AppConfig>(&text) {
                return cfg;
            }
        }
        Self::default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to_path(&Self::config_path())
    }

    pub fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.json");
        let tmp_name = format!("{file_name}.{}.tmp", std::process::id());
        let tmp_path = match path.parent() {
            Some(parent) => parent.join(tmp_name),
            None => PathBuf::from(tmp_name),
        };

        let write_result = (|| -> std::io::Result<()> {
            let mut file = File::create(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "kerkenez_cfg_{label}_{}_{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn deserializes_legacy_config_with_bridge_defaults() {
        let legacy = r#"{"edge_trigger_px": 12, "default_frame_ratio": 0.85}"#;
        let cfg: AppConfig = serde_json::from_str(legacy).expect("legacy config should parse");
        assert_eq!(cfg.edge_trigger_px, 12);
        assert!((cfg.default_frame_ratio - 0.85).abs() < f32::EPSILON);
        assert!(cfg.show_tray_icon);
        assert_eq!(cfg.cursor_bridge, CursorBridgeConfig::default());
        assert!(cfg.cursor_bridge.enabled);
        assert!((cfg.cursor_bridge.max_edge_gap_mm - 80.0).abs() < f64::EPSILON);
        assert!(cfg.cursor_bridge.raycast_fallback);
        assert!((cfg.cursor_bridge.raycast_max_angle_deg - 35.0).abs() < f64::EPSILON);
        assert_eq!(cfg.cursor_bridge.corner_deadzone_px, 24);
        assert!(cfg.cursor_bridge.pause_in_fullscreen);
        assert!(!cfg.cursor_bridge.bridge_while_dragging);
        assert!(!cfg.cursor_bridge.speed_scaling);
        assert_eq!(cfg.cursor_bridge.desk_json_path_override, None);
        assert_eq!(cfg.cursor_bridge.kerkenez_desk_exe_override, None);
    }

    #[test]
    fn partial_cursor_bridge_config_preserves_overrides_and_defaults_rest() {
        let json = r#"{
            "cursor_bridge": {
                "enabled": false,
                "max_edge_gap_mm": 120.5,
                "corner_deadzone_px": 16
            }
        }"#;
        let cfg: AppConfig = serde_json::from_str(json).expect("partial config should parse");
        assert_eq!(cfg.edge_trigger_px, 8);
        assert!((cfg.default_frame_ratio - 0.78).abs() < f32::EPSILON);
        assert!(!cfg.cursor_bridge.enabled);
        assert!((cfg.cursor_bridge.max_edge_gap_mm - 120.5).abs() < f64::EPSILON);
        assert_eq!(cfg.cursor_bridge.corner_deadzone_px, 16);
        assert!(cfg.cursor_bridge.raycast_fallback);
        assert!((cfg.cursor_bridge.raycast_max_angle_deg - 35.0).abs() < f64::EPSILON);
        assert!(cfg.cursor_bridge.pause_in_fullscreen);
        assert!(!cfg.cursor_bridge.bridge_while_dragging);
        assert!(!cfg.cursor_bridge.speed_scaling);
    }

    #[test]
    fn atomic_save_and_load_roundtrip_overwrites_cleanly_without_tmp_leftover() {
        let dir = unique_temp_dir("roundtrip");
        let path = dir.join("config.json");
        let tmp_path = dir.join(format!("config.json.{}.tmp", std::process::id()));

        let initial = AppConfig::default();
        initial.save_to_path(&path).expect("initial save");
        assert!(path.exists());
        assert!(!tmp_path.exists());

        let mut updated = AppConfig {
            edge_trigger_px: 14,
            default_frame_ratio: 0.72,
            show_tray_icon: false,
            cursor_bridge: CursorBridgeConfig {
                enabled: false,
                max_edge_gap_mm: 95.0,
                raycast_fallback: false,
                raycast_max_angle_deg: 25.0,
                corner_deadzone_px: 32,
                pause_in_fullscreen: false,
                bridge_while_dragging: true,
                speed_scaling: true,
                desk_json_path_override: Some(r"C:\Custom\desk.v1.json".into()),
                kerkenez_desk_exe_override: Some(r"C:\Tools\KerkenezDesk.exe".into()),
            },
        };
        updated.save_to_path(&path).expect("overwrite save");
        assert!(!tmp_path.exists());

        let loaded = AppConfig::load_from_path(&path);
        assert_eq!(loaded, updated);

        // Verify another overwrite keeps all fields consistent
        updated.cursor_bridge.enabled = true;
        updated.save_to_path(&path).expect("second overwrite save");
        assert_eq!(AppConfig::load_from_path(&path), updated);
        assert!(!tmp_path.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
