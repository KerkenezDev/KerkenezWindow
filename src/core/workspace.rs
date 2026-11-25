use crate::core::geometry::RectI;
use crate::core::layout::LayoutNode;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

pub const WORKSPACE_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneLaunchKind {
    Explorer,
    Terminal,
    AppPackage,
    Win32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedFramePlacement {
    pub left_ratio: f32,
    pub top_ratio: f32,
    pub width_ratio: f32,
    pub height_ratio: f32,
    pub maximized: bool,
    pub always_on_top: bool,
}

impl SavedFramePlacement {
    pub fn from_bounds(
        frame_rect: RectI,
        work_area: RectI,
        maximized: bool,
        always_on_top: bool,
    ) -> Self {
        let wa_w = work_area.width().max(1) as f32;
        let wa_h = work_area.height().max(1) as f32;
        Self {
            left_ratio: ((frame_rect.left - work_area.left) as f32 / wa_w).clamp(0.0, 0.90),
            top_ratio: ((frame_rect.top - work_area.top) as f32 / wa_h).clamp(0.0, 0.90),
            width_ratio: (frame_rect.width() as f32 / wa_w).clamp(0.25, 1.0),
            height_ratio: (frame_rect.height() as f32 / wa_h).clamp(0.25, 1.0),
            maximized,
            always_on_top,
        }
    }

    pub fn to_bounds(&self, work_area: RectI) -> RectI {
        let wa_w = work_area.width().max(320) as f32;
        let wa_h = work_area.height().max(240) as f32;
        let w = ((wa_w * self.width_ratio.clamp(0.25, 1.0)).round() as i32)
            .clamp(320.min(work_area.width()), work_area.width());
        let h = ((wa_h * self.height_ratio.clamp(0.25, 1.0)).round() as i32)
            .clamp(240.min(work_area.height()), work_area.height());
        let max_left = (work_area.right - w).max(work_area.left);
        let max_top = (work_area.bottom - h).max(work_area.top);
        let left = (work_area.left + (wa_w * self.left_ratio).round() as i32)
            .clamp(work_area.left, max_left);
        let top = (work_area.top + (wa_h * self.top_ratio).round() as i32)
            .clamp(work_area.top, max_top);
        RectI::new(left, top, left + w, top + h)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedPane {
    pub zone_id: usize,
    pub kind: PaneLaunchKind,
    pub exe_path: String,
    pub exe_name: String,
    pub class_name: String,
    pub title_hint: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub explorer_path: Option<String>,
    #[serde(default)]
    pub aumid: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceConfig {
    pub version: u32,
    pub name: String,
    pub layout_template_id: String,
    pub layout: LayoutNode,
    pub frame: SavedFramePlacement,
    pub panes: Vec<SavedPane>,
}

impl WorkspaceConfig {
    pub fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

        let tmp = path.with_extension("kwindow.tmp");
        if fs::write(&tmp, &json).is_ok() {
            if fs::rename(&tmp, path).is_ok() {
                return Ok(());
            }
            let _ = fs::remove_file(&tmp);
        }
        fs::write(path, json)
    }

    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path).map_err(|e| format!("Failed to read file: {e}"))?;
        let mut cfg: WorkspaceConfig =
            serde_json::from_str(&text).map_err(|e| format!("Invalid .kwindow JSON: {e}"))?;
        if cfg.version < 1 {
            return Err(format!("Unsupported .kwindow version {}", cfg.version));
        }
        if cfg.layout.zone_ids().is_empty() {
            return Err("Workspace layout has no zones".into());
        }
        clamp_layout_ratios(&mut cfg.layout);
        Ok(cfg)
    }
}

fn clamp_layout_ratios(node: &mut LayoutNode) {
    if let LayoutNode::Split {
        ratio,
        first,
        second,
        ..
    } = node
    {
        *ratio = ratio.clamp(0.05, 0.95);
        clamp_layout_ratios(first);
        clamp_layout_ratios(second);
    }
}

pub fn sanitize_filename(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(64));
    for ch in raw.chars() {
        if ch.is_control()
            || ch.is_whitespace()
            || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        {
            if !cleaned.is_empty() && !cleaned.ends_with(' ') {
                cleaned.push(' ');
            }
        } else {
            cleaned.push(ch);
        }
        if cleaned.chars().count() >= 64 {
            break;
        }
    }
    let trimmed = cleaned.trim().trim_end_matches('.').trim();
    if trimmed.is_empty() {
        "KerkenezWorkspace".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::layout::{templates_for_aspect, AspectClass};

    #[test]
    fn workspace_roundtrip_preserves_custom_split_ratios_and_pane_kinds() {
        let mut tree = templates_for_aspect(AspectClass::Standard)[4].root.clone(); // std_66_stack
        assert!(tree.set_split_ratio(0, 0.72, 0.1, 0.9));
        assert!(tree.set_split_ratio(1, 0.38, 0.1, 0.9));

        let cfg = WorkspaceConfig {
            version: WORKSPACE_SCHEMA_VERSION,
            name: "Dev Stack".into(),
            layout_template_id: "std_66_stack".into(),
            layout: tree,
            frame: SavedFramePlacement::from_bounds(
                RectI::new(120, 80, 1720, 960),
                RectI::new(0, 0, 1920, 1032),
                false,
                true,
            ),
            panes: vec![
                SavedPane {
                    zone_id: 0,
                    kind: PaneLaunchKind::Explorer,
                    exe_path: r"C:\Windows\explorer.exe".into(),
                    exe_name: "explorer.exe".into(),
                    class_name: "CabinetWClass".into(),
                    title_hint: "Projects".into(),
                    args: vec![],
                    working_dir: None,
                    explorer_path: Some(r"C:\Users\Example\Projects".into()),
                    aumid: None,
                },
                SavedPane {
                    zone_id: 1,
                    kind: PaneLaunchKind::Terminal,
                    exe_path: r"C:\Program Files\WindowsApps\wt.exe".into(),
                    exe_name: "WindowsTerminal.exe".into(),
                    class_name: "CASCADIA_HOSTING_WINDOW_CLASS".into(),
                    title_hint: "PowerShell".into(),
                    args: vec![],
                    working_dir: None,
                    explorer_path: None,
                    aumid: Some("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App".into()),
                },
                SavedPane {
                    zone_id: 2,
                    kind: PaneLaunchKind::Win32,
                    exe_path: r"C:\Program Files\Mozilla Firefox\firefox.exe".into(),
                    exe_name: "firefox.exe".into(),
                    class_name: "MozillaWindowClass".into(),
                    title_hint: "Docs".into(),
                    args: vec!["-new-window".into()],
                    working_dir: None,
                    explorer_path: None,
                    aumid: None,
                },
            ],
        };

        let tmp_path = std::env::temp_dir().join("kerkenez_test_roundtrip.kwindow");
        cfg.save_to_path(&tmp_path).unwrap();
        let loaded = WorkspaceConfig::load_from_path(&tmp_path).unwrap();
        let _ = std::fs::remove_file(&tmp_path);

        assert_eq!(loaded.version, WORKSPACE_SCHEMA_VERSION);
        assert_eq!(loaded.name, "Dev Stack");
        assert_eq!(loaded.layout_template_id, "std_66_stack");
        assert!(loaded.frame.always_on_top);
        assert_eq!(loaded.panes.len(), 3);
        assert_eq!(loaded.panes[0].kind, PaneLaunchKind::Explorer);
        assert_eq!(
            loaded.panes[0].explorer_path.as_deref(),
            Some(r"C:\Users\Example\Projects")
        );
        assert_eq!(loaded.panes[1].kind, PaneLaunchKind::Terminal);
        assert_eq!(loaded.panes[2].kind, PaneLaunchKind::Win32);

        if let LayoutNode::Split {
            ratio,
            second,
            ..
        } = &loaded.layout
        {
            assert!((ratio - 0.72).abs() < 1e-4);
            if let LayoutNode::Split { ratio: r2, .. } = &**second {
                assert!((r2 - 0.38).abs() < 1e-4);
            } else {
                panic!("Expected nested split");
            }
        } else {
            panic!("Expected root split");
        }
    }

    #[test]
    fn saved_frame_placement_scales_cleanly_across_resolutions() {
        let orig_wa = RectI::new(0, 0, 1920, 1032);
        let orig_frame = RectI::new(192, 103, 1728, 929);
        let placement = SavedFramePlacement::from_bounds(orig_frame, orig_wa, false, false);

        let uhd_wa = RectI::new(0, 0, 3840, 2080);
        let scaled = placement.to_bounds(uhd_wa);
        assert!(scaled.left >= uhd_wa.left);
        assert!(scaled.right <= uhd_wa.right);
        assert!(scaled.top >= uhd_wa.top);
        assert!(scaled.bottom <= uhd_wa.bottom);
        assert!((scaled.width() as f32 / uhd_wa.width() as f32 - 0.8).abs() < 0.02);
    }

    #[test]
    fn sanitize_filename_removes_illegal_windows_chars() {
        assert_eq!(
            sanitize_filename(r#"Code / Terminal : <Test> • "1"..."#),
            "Code Terminal Test • 1"
        );
        assert_eq!(sanitize_filename("///:::..."), "KerkenezWorkspace");
    }
}
