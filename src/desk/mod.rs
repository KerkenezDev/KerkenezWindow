pub mod matcher;
pub mod math;
pub mod reader;
pub mod schema;
pub mod transition;
pub mod watcher;

pub use matcher::{
    enumerate_live_displays, match_document_to_displays, DeskMatchOutcome, DeskSnapshot,
    LiveDisplayEnumeration,
};
#[cfg(test)]
pub use matcher::LiveDisplay;
pub use reader::{read_desk_document, resolve_desk_json_path, DeskReadResult};
pub use schema::DeskDocument;
#[cfg(test)]
pub use schema::PixelRect;
pub use watcher::{DeskWatcher, WM_KERKENEZ_DESK_UPDATED};

use std::path::PathBuf;
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

pub const MAX_ENUM_RETRY_ATTEMPTS: u8 = 5;

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum DeskStatus {
    Ready(Arc<DeskSnapshot>),
    Missing(PathBuf),
    InvalidSchema(String),
    ParseError(String),
    UnmatchedTopology {
        active_profile_name: Option<String>,
        matched_count: usize,
        total_live_count: usize,
        total_profile_count: usize,
    },
}

pub struct DeskManager {
    desk_path: PathBuf,
    last_doc: Option<DeskDocument>,
    last_valid_snapshot: Option<Arc<DeskSnapshot>>,
    status: DeskStatus,
    watcher: Option<DeskWatcher>,
    retry_generation: u64,
    retry_attempts_remaining: u8,
}

impl DeskManager {
    pub fn new(desk_json_path_override: Option<&str>) -> Self {
        let desk_path = resolve_desk_json_path(desk_json_path_override);
        Self {
            status: DeskStatus::Missing(desk_path.clone()),
            desk_path,
            last_doc: None,
            last_valid_snapshot: None,
            watcher: None,
            retry_generation: 0,
            retry_attempts_remaining: 0,
        }
    }

    #[allow(dead_code)]
    pub fn desk_path(&self) -> &PathBuf {
        &self.desk_path
    }

    #[allow(dead_code)]
    pub fn status(&self) -> &DeskStatus {
        &self.status
    }

    #[allow(dead_code)]
    pub fn active_snapshot(&self) -> Option<Arc<DeskSnapshot>> {
        match &self.status {
            DeskStatus::Ready(snap) => Some(Arc::clone(snap)),
            _ => self.last_valid_snapshot.clone(),
        }
    }

    pub fn start_watcher(&mut self, notify_hwnd: HWND) {
        self.watcher = Some(DeskWatcher::start_for_hwnd(
            self.desk_path.clone(),
            notify_hwnd,
        ));
    }

    pub fn update_override_path(&mut self, override_path: Option<&str>, notify_hwnd: HWND) -> bool {
        let new_path = resolve_desk_json_path(override_path);
        if new_path != self.desk_path {
            self.desk_path = new_path;
            self.start_watcher(notify_hwnd);
            true
        } else {
            false
        }
    }

    pub fn shutdown(&mut self) {
        if let Some(mut w) = self.watcher.take() {
            w.stop();
        }
    }

    pub fn tray_profile_label(&self) -> Option<String> {
        match &self.status {
            DeskStatus::Ready(snap) => {
                let total = snap.total_live_displays.max(snap.matched_displays.len());
                Some(format!(
                    "{} ({}/{} displays)",
                    snap.profile_name,
                    snap.matched_displays.len(),
                    total
                ))
            }
            DeskStatus::UnmatchedTopology {
                matched_count,
                total_live_count,
                ..
            } => Some(format!(
                "Topology mismatch ({matched_count}/{total_live_count})"
            )),
            DeskStatus::Missing(_) | DeskStatus::InvalidSchema(_) | DeskStatus::ParseError(_) => {
                None
            }
        }
    }

    /// Reads `desk.v1.json` from disk and matches against live displays.
    /// Returns `true` when display enumeration appeared incomplete and a bounded retry should be scheduled.
    pub fn reload_from_disk(&mut self) -> bool {
        let live = enumerate_live_displays();
        self.reload_from_disk_with_live(&live, true)
    }

    pub fn reload_from_disk_with_live(
        &mut self,
        live: &LiveDisplayEnumeration,
        reset_retries: bool,
    ) -> bool {
        if reset_retries {
            self.retry_generation = self.retry_generation.wrapping_add(1);
            self.retry_attempts_remaining = MAX_ENUM_RETRY_ATTEMPTS;
        }

        match read_desk_document(&self.desk_path) {
            DeskReadResult::Loaded(doc) => {
                let incomplete = self.apply_document_match(doc, live);
                incomplete && self.retry_attempts_remaining > 0
            }
            DeskReadResult::Missing(path) => {
                self.last_doc = None;
                self.last_valid_snapshot = None;
                self.status = DeskStatus::Missing(path);
                false
            }
            DeskReadResult::InvalidSchema(err) => {
                // Preserve previous valid snapshot in memory on invalid schema.
                if let Some(prev) = self.last_valid_snapshot.clone() {
                    self.status = DeskStatus::Ready(prev);
                } else {
                    self.status = DeskStatus::InvalidSchema(err);
                }
                false
            }
            DeskReadResult::ParseError(err) => {
                // Preserve previous valid snapshot in memory on parse failure.
                if let Some(prev) = self.last_valid_snapshot.clone() {
                    self.status = DeskStatus::Ready(prev);
                } else {
                    self.status = DeskStatus::ParseError(err);
                }
                false
            }
        }
    }

    /// Re-matches the cached document against freshly enumerated live Windows displays.
    /// Returns `true` when enumeration appeared incomplete and a bounded retry should be scheduled.
    pub fn rematch_live_displays(&mut self, reset_retries: bool) -> bool {
        if reset_retries {
            self.retry_generation = self.retry_generation.wrapping_add(1);
            self.retry_attempts_remaining = MAX_ENUM_RETRY_ATTEMPTS;
        }
        let Some(doc) = self.last_doc.clone() else {
            return self.reload_from_disk();
        };
        let live = enumerate_live_displays();
        let incomplete = self.apply_document_match(doc, &live);
        incomplete && self.retry_attempts_remaining > 0
    }

    /// Runs one bounded retry step for post-wake / hot-plug enumeration lag.
    /// Returns `true` if more retries should remain armed.
    pub fn run_enum_retry_step(&mut self) -> bool {
        if self.retry_attempts_remaining == 0 {
            return false;
        }
        self.retry_attempts_remaining -= 1;
        let still_incomplete = self.rematch_live_displays(false);
        still_incomplete && self.retry_attempts_remaining > 0
    }

    fn apply_document_match(&mut self, doc: DeskDocument, live: &LiveDisplayEnumeration) -> bool {
        if live.enumeration_incomplete && self.retry_attempts_remaining > 0 && self.last_valid_snapshot.is_some() {
            // Do not clobber a valid cached snapshot with a transiently incomplete topology.
            self.last_doc = Some(doc);
            return true;
        }

        let outcome = match_document_to_displays(&doc, live);
        self.last_doc = Some(doc);
        match outcome {
            DeskMatchOutcome::Ready(snap) => {
                let arc = Arc::new(snap);
                if !live.enumeration_incomplete {
                    self.last_valid_snapshot = Some(Arc::clone(&arc));
                }
                self.status = DeskStatus::Ready(arc);
            }
            DeskMatchOutcome::UnmatchedTopology {
                active_profile_name,
                matched_count,
                total_live_count,
                total_profile_count,
            } => {
                if !live.enumeration_incomplete {
                    self.last_valid_snapshot = None;
                }
                self.status = DeskStatus::UnmatchedTopology {
                    active_profile_name,
                    matched_count,
                    total_live_count,
                    total_profile_count,
                };
            }
        }
        live.enumeration_incomplete
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    const REAL_THREE_DISPLAY_FIXTURE: &str = r##"{
      "schemaVersion": 1,
      "updatedAtUtc": "2026-12-23T10:22:52.2215396+00:00",
      "coordinateSystem": {
        "units": "mm",
        "handedness": "right",
        "upAxis": "+Y",
        "forwardAxis": "-Z"
      },
      "activeProfileId": "698dc3d7-4ac1-4ed1-a9fa-af4ed5d258dd",
      "profiles": [
        {
          "id": "698dc3d7-4ac1-4ed1-a9fa-af4ed5d258dd",
          "name": "Desk Setup",
          "topologyFingerprint": "19bffad62fea389f18028cfbf5c5895b2749d037f30153898579e5fb2326f285",
          "originReference": { "kind": "desk_center", "deskPlaneYMm": 0 },
          "viewer": {
            "eyePositionMm": { "x": -28.649, "y": 48.321, "z": 646.327, "length": 648.763, "lengthSquared": 420893.678 },
            "orientationQuat": [-0.0695, -0.0464, 0.0019, 0.9965],
            "headRadiusMm": 90,
            "fovHorizontalDeg": 78.038,
            "source": "photo_calibrated",
            "forwardDirection": { "x": 0.09, "y": -0.13, "z": -0.98, "length": 1 },
            "unknownFutureField": { "nested": [1, 2, 3] }
          },
          "displays": [
            {
              "id": "ne160",
              "displayName": "NE160QDM-NYM",
              "colorTagHex": "#6C7CFF",
              "isVisible": true,
              "isLocked": false,
              "hardware": {
                "edidFingerprint": "BOE-0D16-00000000-DEVFF17FCBF",
                "monitorDevicePath": "\\\\?\\DISPLAY#BOE0D16#5&3736b937&0&UID4353#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}",
                "gdiDeviceName": "\\\\.\\DISPLAY1",
                "isVirtual": false,
                "isConnected": true
              },
              "desktop": {
                "pixelRect": { "x": 0, "y": 0, "width": 2560, "height": 1600 },
                "nativeResolution": { "width": 2560, "height": 1600 },
                "dpiScale": 1.5,
                "orientationDegrees": 0,
                "refreshHz": 165,
                "isPrimary": true
              },
              "physical": {
                "activeWidthMm": 344,
                "activeHeightMm": 215,
                "diagonalInches": 16,
                "bezelsMm": { "top": 6, "bottom": 12, "left": 6, "right": 6 },
                "thicknessMm": 18,
                "curvatureAxis": "horizontal",
                "sizeSource": "edid"
              },
              "pose": {
                "centerPositionMm": { "x": 0, "y": 0, "z": 0, "length": 0 },
                "rotationQuat": [0, 0, 0, 1],
                "eulerDegHint": { "yaw": 0, "pitch": 0, "roll": 0 },
                "poseSource": "photo_calibrated",
                "calibrationRmseMm": 1.96
              }
            },
            {
              "id": "arzopa",
              "displayName": "ARZOPA",
              "hardware": {
                "edidFingerprint": "GWD-2160-72630209",
                "monitorDevicePath": "\\\\?\\DISPLAY#GWD2160#5&3736b937&0&UID4354#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}",
                "gdiDeviceName": "\\\\.\\DISPLAY2",
                "isVirtual": false,
                "isConnected": true
              },
              "desktop": {
                "pixelRect": { "x": -2560, "y": 0, "width": 2560, "height": 1600 },
                "nativeResolution": { "width": 2560, "height": 1600 },
                "dpiScale": 1.5,
                "orientationDegrees": 0,
                "refreshHz": 60.24,
                "isPrimary": false
              },
              "physical": {
                "activeWidthMm": 344,
                "activeHeightMm": 215,
                "bezelsMm": { "top": 6, "bottom": 12, "left": 6, "right": 6 }
              },
              "pose": {
                "centerPositionMm": { "x": -351.275, "y": -4.928, "z": 51.233 },
                "rotationQuat": [-0.0121, 0.1413, 0.0137, 0.9898],
                "poseSource": "photo_calibrated",
                "calibrationRmseMm": 0.92
              }
            },
            {
              "id": "tabs8",
              "displayName": "Tab S8",
              "hardware": {
                "edidFingerprint": "MTT-1337-1EE71EE7-VIRT4F16E63B",
                "monitorDevicePath": "\\\\?\\DISPLAY#MTT1337#1&28a6823a&2&UID256#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}",
                "gdiDeviceName": "\\\\.\\DISPLAY18",
                "isVirtual": true,
                "isConnected": true
              },
              "desktop": {
                "pixelRect": { "x": -2560, "y": 1600, "width": 2560, "height": 1600 },
                "nativeResolution": { "width": 2560, "height": 1600 },
                "dpiScale": 1.5,
                "orientationDegrees": 0,
                "refreshHz": 120,
                "isPrimary": false
              },
              "physical": {
                "activeWidthMm": 243.4,
                "activeHeightMm": 137.1,
                "bezelsMm": { "top": 6, "bottom": 12, "left": 6, "right": 6 }
              },
              "pose": {
                "centerPositionMm": { "x": -317.666, "y": -147.642, "z": 118.576 },
                "rotationQuat": [-0.5776, 0.1079, 0.0923, 0.8039],
                "poseSource": "mated"
              },
              "mateConstraint": {
                "targetDisplayId": "arzopa",
                "sourceEdge": "top",
                "targetEdge": "bottom",
                "hingeAngleDeg": 70,
                "edgeSlideMm": 10.0066,
                "gapMm": 0
              }
            }
          ]
        }
      ]
    }"##;

    fn temp_desk_path(label: &str) -> (PathBuf, PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "kerkenez_desk_{label}_{}_{nanos}",
            std::process::id()
        ));
        let path = dir.join("desk.v1.json");
        (dir, path)
    }

    #[test]
    fn deserializes_real_three_display_fixture_and_ignores_unknown_fields() {
        let doc: DeskDocument =
            serde_json::from_str(REAL_THREE_DISPLAY_FIXTURE).expect("fixture should parse");
        doc.validate().expect("fixture should validate");
        let p = &doc.profiles[0];
        assert_eq!(p.name, "Desk Setup");
        assert_eq!(p.displays.len(), 3);
        assert!((p.viewer.eye_position_mm.z - 646.327).abs() < 1e-3);
        assert!(p.displays[2].hardware.is_virtual);
        let mate = p.displays[2].mate_constraint.as_ref().unwrap();
        assert_eq!(mate.hinge_angle_deg, 70.0);
        assert_eq!(p.displays[2].physical.bezels_mm.bottom, 12.0);
        assert!((p.displays[2].pose.rotation_quat[0] - (-0.5776)).abs() < 1e-4);
    }

    #[test]
    fn portrait_display_does_not_double_swap_dimensions() {
        let json = r#"{
            "schemaVersion": 1,
            "coordinateSystem": {"units":"mm","handedness":"right","upAxis":"+Y","forwardAxis":"-Z"},
            "activeProfileId": "p1",
            "profiles": [{
                "id": "p1",
                "name": "Portrait Test",
                "displays": [
                    {
                        "id": "main", "displayName": "Main",
                        "hardware": {"edidFingerprint":"FP-MAIN"},
                        "desktop": {"pixelRect":{"x":0,"y":0,"width":2560,"height":1440},"orientationDegrees":0},
                        "physical": {"activeWidthMm":597.0,"activeHeightMm":336.0},
                        "pose": {"centerPositionMm":{"x":0,"y":0,"z":0},"rotationQuat":[0,0,0,1]}
                    },
                    {
                        "id": "side", "displayName": "Side Portrait",
                        "hardware": {"edidFingerprint":"FP-PORT"},
                        "desktop": {"pixelRect":{"x":2560,"y":-200,"width":1080,"height":1920},"orientationDegrees":90},
                        "physical": {"activeWidthMm":336.0,"activeHeightMm":597.0,"curvatureAxis":"vertical"},
                        "pose": {"centerPositionMm":{"x":480,"y":0,"z":0},"rotationQuat":[0,0,0,1]}
                    }
                ]
            }]
        }"#;
        let doc: DeskDocument = serde_json::from_str(json).unwrap();
        doc.validate().unwrap();
        let live = LiveDisplayEnumeration {
            displays: vec![
                LiveDisplay {
                    gdi_device_name: r"\\.\DISPLAY1".into(),
                    friendly_name: "Main".into(),
                    monitor_device_path: String::new(),
                    edid_fingerprint: "FP-MAIN".into(),
                    pixel_rect: PixelRect { x: 0, y: 0, width: 2560, height: 1440 },
                    native_width: 2560,
                    native_height: 1440,
                    orientation_degrees: 0,
                    is_primary: true,
                    is_virtual: false,
                },
                LiveDisplay {
                    gdi_device_name: r"\\.\DISPLAY2".into(),
                    friendly_name: "Side Portrait".into(),
                    monitor_device_path: String::new(),
                    edid_fingerprint: "FP-PORT".into(),
                    pixel_rect: PixelRect { x: 2560, y: -200, width: 1080, height: 1920 },
                    native_width: 1920,
                    native_height: 1080,
                    orientation_degrees: 90,
                    is_primary: false,
                    is_virtual: false,
                },
            ],
            gdi_monitor_count: 2,
            enumeration_incomplete: false,
        };
        let DeskMatchOutcome::Ready(snap) = match_document_to_displays(&doc, &live) else {
            panic!("expected Ready");
        };
        let side = snap.matched_displays.iter().find(|m| m.node.id == "side").unwrap();
        assert_eq!(side.node.physical.active_width_mm, 336.0);
        assert_eq!(side.node.physical.active_height_mm, 597.0);
    }

    #[test]
    fn preserves_last_valid_snapshot_on_invalid_json_and_handles_missing_file() {
        let (dir, path) = temp_desk_path("preserve");
        let mut mgr = DeskManager::new(Some(path.to_str().unwrap()));

        // Missing file degrades cleanly.
        assert!(!mgr.reload_from_disk());
        assert!(matches!(mgr.status(), DeskStatus::Missing(_)));
        assert_eq!(mgr.tray_profile_label(), None);

        // Write valid 3-display fixture.
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, REAL_THREE_DISPLAY_FIXTURE).unwrap();
        let live = LiveDisplayEnumeration {
            displays: vec![
                LiveDisplay {
                    gdi_device_name: r"\\.\DISPLAY1".into(),
                    friendly_name: "NE160".into(),
                    monitor_device_path: String::new(),
                    edid_fingerprint: "BOE-0D16-00000000-DEVFF17FCBF".into(),
                    pixel_rect: PixelRect { x: 0, y: 0, width: 2560, height: 1600 },
                    native_width: 2560,
                    native_height: 1600,
                    orientation_degrees: 0,
                    is_primary: true,
                    is_virtual: false,
                },
                LiveDisplay {
                    gdi_device_name: r"\\.\DISPLAY2".into(),
                    friendly_name: "ARZOPA".into(),
                    monitor_device_path: String::new(),
                    edid_fingerprint: "GWD-2160-72630209".into(),
                    pixel_rect: PixelRect { x: -2560, y: 0, width: 2560, height: 1600 },
                    native_width: 2560,
                    native_height: 1600,
                    orientation_degrees: 0,
                    is_primary: false,
                    is_virtual: false,
                },
                LiveDisplay {
                    gdi_device_name: r"\\.\DISPLAY18".into(),
                    friendly_name: "Tab S8".into(),
                    monitor_device_path: String::new(),
                    edid_fingerprint: "MTT-1337-1EE71EE7-VIRT4F16E63B".into(),
                    pixel_rect: PixelRect { x: -2560, y: 1600, width: 2560, height: 1600 },
                    native_width: 2560,
                    native_height: 1600,
                    orientation_degrees: 0,
                    is_primary: false,
                    is_virtual: true,
                },
            ],
            gdi_monitor_count: 3,
            enumeration_incomplete: false,
        };
        assert!(!mgr.reload_from_disk_with_live(&live, true));
        assert_eq!(
            mgr.tray_profile_label().as_deref(),
            Some("Desk Setup (3/3 displays)")
        );

        // Overwrite with invalid JSON -> last valid snapshot preserved!
        fs::write(&path, "{ broken json ").unwrap();
        assert!(!mgr.reload_from_disk_with_live(&live, true));
        assert_eq!(
            mgr.tray_profile_label().as_deref(),
            Some("Desk Setup (3/3 displays)")
        );

        // Overwrite with wrong schemaVersion -> last valid snapshot preserved!
        fs::write(
            &path,
            r#"{"schemaVersion":99,"coordinateSystem":{"units":"mm","handedness":"right","upAxis":"+Y","forwardAxis":"-Z"}}"#,
        )
        .unwrap();
        assert!(!mgr.reload_from_disk_with_live(&live, true));
        assert_eq!(
            mgr.tray_profile_label().as_deref(),
            Some("Desk Setup (3/3 displays)")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "Requires live desktop monitors and user APPDATA desk.v1.json"]
    fn live_machine_smoke_check() {
        let mut mgr = DeskManager::new(None);
        println!("desk_path = {}", mgr.desk_path().display());
        let live = enumerate_live_displays();
        println!(
            "live displays: {} (gdi_count={}, incomplete={})",
            live.displays.len(),
            live.gdi_monitor_count,
            live.enumeration_incomplete
        );
        for d in &live.displays {
            println!(
                "  - {} ({}) fp={} rect=({},{},{}x{}) virt={} prim={}",
                d.gdi_device_name,
                d.friendly_name,
                d.edid_fingerprint,
                d.pixel_rect.x,
                d.pixel_rect.y,
                d.pixel_rect.width,
                d.pixel_rect.height,
                d.is_virtual,
                d.is_primary
            );
        }
        let retry = mgr.reload_from_disk_with_live(&live, true);
        println!("retry_needed = {retry}");
        println!("tray_profile_label = {:?}", mgr.tray_profile_label());
        match mgr.status() {
            DeskStatus::Ready(snap) => {
                println!(
                    "READY profile='{}' matched={}/{} exact={} drifted={}",
                    snap.profile_name,
                    snap.matched_displays.len(),
                    snap.total_live_displays,
                    snap.exact_topology_match,
                    snap.arrangement_drifted
                );
                for m in &snap.matched_displays {
                    println!(
                        "  * '{}' tier={:?} drifted={} live_rect=({},{},{}x{})",
                        m.node.display_name,
                        m.match_tier,
                        m.arrangement_drifted,
                        m.live_pixel_rect.x,
                        m.live_pixel_rect.y,
                        m.live_pixel_rect.width,
                        m.live_pixel_rect.height
                    );
                }
            }
            other => println!("STATUS = {other:?}"),
        }
    }
}
