use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeskDocument {
    pub schema_version: u32,
    #[serde(default)]
    pub updated_at_utc: String,
    pub coordinate_system: CoordinateSystemSpec,
    #[serde(default)]
    pub active_profile_id: String,
    #[serde(default)]
    pub profiles: Vec<DeskProfile>,
}

impl DeskDocument {
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != 1 {
            return Err(format!(
                "Unsupported schemaVersion '{}'; expected 1",
                self.schema_version
            ));
        }
        if !self.coordinate_system.units.eq_ignore_ascii_case("mm") {
            return Err(format!(
                "Unsupported coordinateSystem.units '{}'; expected 'mm'",
                self.coordinate_system.units
            ));
        }
        if !self
            .coordinate_system
            .handedness
            .eq_ignore_ascii_case("right")
        {
            return Err(format!(
                "Unsupported coordinateSystem.handedness '{}'; expected 'right'",
                self.coordinate_system.handedness
            ));
        }
        if self.coordinate_system.up_axis != "+Y" {
            return Err(format!(
                "Unsupported coordinateSystem.upAxis '{}'; expected '+Y'",
                self.coordinate_system.up_axis
            ));
        }
        if self.coordinate_system.forward_axis != "-Z" {
            return Err(format!(
                "Unsupported coordinateSystem.forwardAxis '{}'; expected '-Z'",
                self.coordinate_system.forward_axis
            ));
        }

        for (pi, profile) in self.profiles.iter().enumerate() {
            if !is_valid_quat(profile.viewer.orientation_quat) {
                return Err(format!(
                    "profiles[{pi}].viewer.orientationQuat must be finite and non-zero"
                ));
            }
            for (di, disp) in profile.displays.iter().enumerate() {
                if !disp.physical.active_width_mm.is_finite() || disp.physical.active_width_mm <= 0.0
                {
                    return Err(format!(
                        "profiles[{pi}].displays[{di}].physical.activeWidthMm must be > 0"
                    ));
                }
                if !disp.physical.active_height_mm.is_finite()
                    || disp.physical.active_height_mm <= 0.0
                {
                    return Err(format!(
                        "profiles[{pi}].displays[{di}].physical.activeHeightMm must be > 0"
                    ));
                }
                if disp.desktop.pixel_rect.width <= 0 || disp.desktop.pixel_rect.height <= 0 {
                    return Err(format!(
                        "profiles[{pi}].displays[{di}].desktop.pixelRect dimensions must be > 0"
                    ));
                }
                if !matches!(disp.desktop.orientation_degrees, 0 | 90 | 180 | 270) {
                    return Err(format!(
                        "profiles[{pi}].displays[{di}].desktop.orientationDegrees '{}' must be 0, 90, 180, or 270",
                        disp.desktop.orientation_degrees
                    ));
                }
                if !is_valid_quat(disp.pose.rotation_quat) {
                    return Err(format!(
                        "profiles[{pi}].displays[{di}].pose.rotationQuat must be finite and non-zero"
                    ));
                }
                if let Some(radius) = disp.physical.curvature_radius_mm {
                    if !radius.is_finite() || radius <= 0.0 {
                        return Err(format!(
                            "profiles[{pi}].displays[{di}].physical.curvatureRadiusMm must be > 0"
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

fn is_valid_quat(q: [f64; 4]) -> bool {
    if !q.iter().all(|c| c.is_finite()) {
        return false;
    }
    let len_sq = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    len_sq > 1e-12
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordinateSystemSpec {
    pub units: String,
    pub handedness: String,
    pub up_axis: String,
    pub forward_axis: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeskProfile {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub topology_fingerprint: String,
    #[serde(default)]
    pub origin_reference: OriginReferenceSpec,
    #[serde(default)]
    pub viewer: ViewerStage,
    #[serde(default)]
    pub displays: Vec<DisplayNode>,
    #[serde(default)]
    pub references: Vec<ReferenceItem>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OriginReferenceSpec {
    #[serde(default = "default_origin_kind")]
    pub kind: String,
    #[serde(default)]
    pub anchor_id: Option<String>,
    #[serde(default)]
    pub desk_plane_y_mm: f64,
}

fn default_origin_kind() -> String {
    "desk_center".to_string()
}

impl Default for OriginReferenceSpec {
    fn default() -> Self {
        Self {
            kind: default_origin_kind(),
            anchor_id: None,
            desk_plane_y_mm: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewerStage {
    #[serde(default)]
    pub eye_position_mm: Vec3,
    #[serde(default = "default_identity_quat")]
    pub orientation_quat: [f64; 4],
    #[serde(default = "default_head_radius_mm")]
    pub head_radius_mm: f64,
    #[serde(default = "default_fov_deg")]
    pub fov_horizontal_deg: f64,
    #[serde(default = "default_manual_source")]
    pub source: String,
}

fn default_identity_quat() -> [f64; 4] {
    [0.0, 0.0, 0.0, 1.0]
}

fn default_head_radius_mm() -> f64 {
    90.0
}

fn default_fov_deg() -> f64 {
    100.0
}

fn default_manual_source() -> String {
    "manual".to_string()
}

impl Default for ViewerStage {
    fn default() -> Self {
        Self {
            eye_position_mm: Vec3 {
                x: 0.0,
                y: 450.0,
                z: 0.0,
            },
            orientation_quat: default_identity_quat(),
            head_radius_mm: default_head_radius_mm(),
            fov_horizontal_deg: default_fov_deg(),
            source: default_manual_source(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayNode {
    pub id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub color_tag_hex: String,
    #[serde(default = "default_true")]
    pub is_visible: bool,
    #[serde(default)]
    pub is_locked: bool,
    pub hardware: HardwareSpec,
    pub desktop: DesktopSpec,
    pub physical: PhysicalSpec,
    pub pose: DisplayPose,
    #[serde(default)]
    pub mate_constraint: Option<MateConstraint>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareSpec {
    #[serde(default)]
    pub edid_fingerprint: String,
    #[serde(default)]
    pub monitor_device_path: String,
    #[serde(default)]
    pub gdi_device_name: String,
    #[serde(default)]
    pub is_virtual: bool,
    #[serde(default = "default_true")]
    pub is_connected: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PixelSize {
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopSpec {
    pub pixel_rect: PixelRect,
    #[serde(default)]
    pub native_resolution: PixelSize,
    #[serde(default = "default_one")]
    pub dpi_scale: f64,
    #[serde(default)]
    pub orientation_degrees: i32,
    #[serde(default = "default_refresh_hz")]
    pub refresh_hz: f64,
    #[serde(default)]
    pub is_primary: bool,
}

fn default_one() -> f64 {
    1.0
}

fn default_refresh_hz() -> f64 {
    60.0
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BezelsMm {
    #[serde(default)]
    pub top: f64,
    #[serde(default)]
    pub bottom: f64,
    #[serde(default)]
    pub left: f64,
    #[serde(default)]
    pub right: f64,
}

/// Physical panel dimensions stored in oriented screen-local space (`+X` right, `+Y` up).
/// For portrait displays (`90°` / `270°`), `active_width_mm`, `active_height_mm`, `bezels_mm`,
/// and `curvature_axis` are already oriented — never swap them again.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhysicalSpec {
    pub active_width_mm: f64,
    pub active_height_mm: f64,
    #[serde(default)]
    pub diagonal_inches: f64,
    #[serde(default)]
    pub bezels_mm: BezelsMm,
    #[serde(default)]
    pub thickness_mm: f64,
    #[serde(default)]
    pub curvature_radius_mm: Option<f64>,
    #[serde(default = "default_curvature_axis")]
    pub curvature_axis: String,
    #[serde(default)]
    pub size_source: String,
}

fn default_curvature_axis() -> String {
    "horizontal".to_string()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EulerDegHint {
    #[serde(default)]
    pub yaw: f64,
    #[serde(default)]
    pub pitch: f64,
    #[serde(default)]
    pub roll: f64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayPose {
    pub center_position_mm: Vec3,
    pub rotation_quat: [f64; 4],
    #[serde(default)]
    pub euler_deg_hint: EulerDegHint,
    #[serde(default)]
    pub pose_source: String,
    #[serde(default)]
    pub calibration_rmse_mm: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MateConstraint {
    pub target_display_id: String,
    pub source_edge: String,
    pub target_edge: String,
    #[serde(default)]
    pub hinge_angle_deg: f64,
    #[serde(default)]
    pub edge_slide_mm: f64,
    #[serde(default)]
    pub gap_mm: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceItem {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub position_mm: Vec3,
    #[serde(default = "default_identity_quat")]
    pub orientation_quat: [f64; 4],
    #[serde(default)]
    pub normal: Vec3,
    #[serde(default)]
    pub secondary_point_mm: Option<Vec3>,
    #[serde(default)]
    pub target_entity_id: Option<String>,
    #[serde(default)]
    pub secondary_entity_id: Option<String>,
    #[serde(default = "default_true")]
    pub is_visible: bool,
    #[serde(default)]
    pub is_locked: bool,
    #[serde(default)]
    pub color_tag_hex: String,
}
