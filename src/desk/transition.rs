#![allow(dead_code)]

use crate::desk::matcher::MatchedDisplay;
use crate::desk::math::{Curvature, DisplayEdge, PreparedEdge, SurfaceModel, Vec2};
use crate::desk::schema::{PixelRect, Vec3, ViewerStage};

const MIN_SEAM_OVERLAP_MM: f64 = 1.0;
const RAYCAST_STEP_DEG: f64 = 0.5;
const MAX_LATERAL_OVERHANG_CAP_MM: f64 = 15.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionMethod {
    DihedralEdge,
    ViewerRaycast,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitionParams {
    pub max_edge_gap_mm: f64,
    pub raycast_fallback: bool,
    pub raycast_max_angle_deg: f64,
    pub corner_deadzone_px: i32,
    pub entry_margin_px: i32,
}

impl Default for TransitionParams {
    fn default() -> Self {
        Self {
            max_edge_gap_mm: 80.0,
            raycast_fallback: true,
            raycast_max_angle_deg: 35.0,
            corner_deadzone_px: 24,
            entry_margin_px: 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitionResult {
    pub target_display_idx: usize,
    pub target_px_x: i32,
    pub target_px_y: i32,
    pub target_u: f64,
    pub target_v: f64,
    pub entry_edge: DisplayEdge,
    pub gap_mm: f64,
    pub method: TransitionMethod,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedDisplay {
    pub id: String,
    pub display_name: String,
    pub is_visible: bool,
    pub surface: SurfaceModel,
    pub bounding_center_mm: Vec3,
    pub bounding_radius_mm: f64,
    pub aabb_min_mm: Vec3,
    pub aabb_max_mm: Vec3,
    pub px_per_mm_x: f64,
    pub px_per_mm_y: f64,
    pub edges: [PreparedEdge; 4],
}

impl PreparedDisplay {
    pub fn from_matched(m: &MatchedDisplay) -> Self {
        let curv = Curvature::from_spec(
            m.node.physical.curvature_radius_mm,
            &m.node.physical.curvature_axis,
        );
        let surface = SurfaceModel::new(
            m.live_pixel_rect,
            m.node.physical.active_width_mm,
            m.node.physical.active_height_mm,
            m.node.physical.bezels_mm,
            m.node.pose.center_position_mm,
            m.node.pose.rotation_quat,
            curv,
        );
        let (bounding_center_mm, bounding_radius_mm, aabb_min_mm, aabb_max_mm) =
            surface.compute_bounds();
        let edges = [
            surface.build_prepared_edge(DisplayEdge::Left),
            surface.build_prepared_edge(DisplayEdge::Right),
            surface.build_prepared_edge(DisplayEdge::Top),
            surface.build_prepared_edge(DisplayEdge::Bottom),
        ];
        Self {
            id: m.node.id.clone(),
            display_name: m.node.display_name.clone(),
            is_visible: m.node.is_visible,
            surface,
            bounding_center_mm,
            bounding_radius_mm,
            aabb_min_mm,
            aabb_max_mm,
            px_per_mm_x: m.live_pixel_rect.width.max(1) as f64 / m.node.physical.active_width_mm,
            px_per_mm_y: m.live_pixel_rect.height.max(1) as f64 / m.node.physical.active_height_mm,
            edges,
        }
    }

    #[inline]
    pub fn live_pixel_rect(&self) -> PixelRect {
        self.surface.pixel_rect
    }

    #[inline]
    fn edge_bezel_mm(&self, edge: DisplayEdge) -> f64 {
        self.edges[edge.index()].bezel_mm
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedTopology {
    pub viewer_eye_mm: Vec3,
    pub viewer_quat: crate::desk::math::Quat,
    pub displays: Vec<PreparedDisplay>,
    /// Precomputed positive-overlap adjacency matrix indexed by:
    /// `((src_idx * 4 + src_edge) * n + dst_idx) * 4 + dst_edge`.
    edge_overlaps: Vec<bool>,
}

impl PreparedTopology {
    pub fn from_matched(viewer: &ViewerStage, matched: &[MatchedDisplay]) -> Self {
        let displays: Vec<PreparedDisplay> =
            matched.iter().map(PreparedDisplay::from_matched).collect();
        let n = displays.len();
        let mut edge_overlaps = vec![false; n * 4 * n * 4];

        for si in 0..n {
            for se in DisplayEdge::ALL {
                let src_edge = &displays[si].edges[se.index()];
                for di in 0..n {
                    if si == di {
                        continue;
                    }
                    for de in DisplayEdge::ALL {
                        let dst_edge = &displays[di].edges[de.index()];
                        let overlaps = edges_have_positive_overlap(src_edge, dst_edge);
                        let idx = ((si * 4 + se.index()) * n + di) * 4 + de.index();
                        edge_overlaps[idx] = overlaps;
                    }
                }
            }
        }

        Self {
            viewer_eye_mm: viewer.eye_position_mm,
            viewer_quat: crate::desk::math::Quat::from_array(viewer.orientation_quat),
            displays,
            edge_overlaps,
        }
    }

    #[inline]
    pub fn has_positive_edge_overlap(
        &self,
        src_idx: usize,
        src_edge: DisplayEdge,
        dst_idx: usize,
        dst_edge: DisplayEdge,
    ) -> bool {
        let n = self.displays.len();
        if src_idx >= n || dst_idx >= n || src_idx == dst_idx {
            return false;
        }
        let idx = ((src_idx * 4 + src_edge.index()) * n + dst_idx) * 4 + dst_edge.index();
        self.edge_overlaps[idx]
    }

    /// Zero-allocation two-step 3D cursor transition solver:
    /// 1) Dihedral edge unfolding within `max_edge_gap_mm` with positive seam overlap and lateral overhang guard.
    /// 2) Optional viewer-eye raycast fallback up to `raycast_max_angle_deg`.
    pub fn resolve_transition(
        &self,
        source_idx: usize,
        exit_u: f64,
        exit_v: f64,
        exit_dir_uv: Vec2,
        params: &TransitionParams,
    ) -> Option<TransitionResult> {
        let source = self.displays.get(source_idx)?;
        if exit_dir_uv.length_sq() < 1e-8 {
            return None;
        }

        let dir_uv = exit_dir_uv.normalize();
        let src_edge = DisplayEdge::from_uv_and_dir(exit_u, exit_v, dir_uv);
        let exit_sample = source.surface.uv_to_world(exit_u, exit_v);
        let out_dir_3d =
            (exit_sample.tang_u * dir_uv.x + exit_sample.tang_v * dir_uv.y).normalize();

        if let Some(hit) = self.try_dihedral_edge(
            source_idx,
            src_edge,
            exit_sample.position_mm,
            out_dir_3d,
            params,
        ) {
            return Some(hit);
        }

        if params.raycast_fallback && params.raycast_max_angle_deg > 0.0 {
            return self.try_viewer_eye_raycast(
                source_idx,
                exit_sample.position_mm,
                out_dir_3d,
                params,
            );
        }

        None
    }

    fn try_dihedral_edge(
        &self,
        source_idx: usize,
        src_edge: DisplayEdge,
        exit_pos: Vec3,
        out_dir_3d: Vec3,
        params: &TransitionParams,
    ) -> Option<TransitionResult> {
        let max_gap = params.max_edge_gap_mm;
        if max_gap <= 0.0 {
            return None;
        }

        let mut best: Option<TransitionResult> = None;
        let mut best_dist = max_gap;

        for (di, dst) in self.displays.iter().enumerate() {
            if di == source_idx || !dst.is_visible {
                continue;
            }
            // Fast bounding-sphere rejection
            if exit_pos.dist(dst.bounding_center_mm) - dst.bounding_radius_mm > best_dist {
                continue;
            }

            // Candidate A: direct ray along source tangent onto dst (with bezels for tolerance)
            if let Some(ray_hit) = dst.surface.ray_intersect(exit_pos, out_dir_3d, true) {
                if ray_hit.distance_mm <= best_dist {
                    let dst_edge = nearest_edge_from_raw_uv(ray_hit.u, ray_hit.v);
                    if self.has_positive_edge_overlap(source_idx, src_edge, di, dst_edge)
                        && within_lateral_overhang(dst, dst_edge, ray_hit.u, ray_hit.v)
                    {
                        best_dist = ray_hit.distance_mm;
                        best = Some(build_result(
                            di,
                            dst,
                            ray_hit.u,
                            ray_hit.v,
                            dst_edge,
                            ray_hit.distance_mm,
                            TransitionMethod::DihedralEdge,
                            params.entry_margin_px,
                        ));
                        continue;
                    }
                }
            }

            // Candidate B: dihedral hinge projection onto dst surface
            let proj = dst.surface.project_world_point(exit_pos);
            if proj.distance_mm <= best_dist {
                let dst_edge = nearest_edge_from_raw_uv(proj.raw_u, proj.raw_v);
                if !self.has_positive_edge_overlap(source_idx, src_edge, di, dst_edge) {
                    continue;
                }
                if !within_lateral_overhang(dst, dst_edge, proj.raw_u, proj.raw_v) {
                    continue;
                }
                let to_dst = proj.world_point_mm - exit_pos;
                let dist_to_dst = to_dst.length();
                if dist_to_dst >= 1e-3 && out_dir_3d.dot(to_dst * (1.0 / dist_to_dst)) <= 0.25 {
                    continue;
                }
                best_dist = proj.distance_mm;
                best = Some(build_result(
                    di,
                    dst,
                    proj.clamped_u,
                    proj.clamped_v,
                    dst_edge,
                    proj.distance_mm,
                    TransitionMethod::DihedralEdge,
                    params.entry_margin_px,
                ));
            }
        }

        best
    }

    fn try_viewer_eye_raycast(
        &self,
        source_idx: usize,
        exit_pos: Vec3,
        out_dir_3d: Vec3,
        params: &TransitionParams,
    ) -> Option<TransitionResult> {
        let eye = self.viewer_eye_mm;
        let to_exit = exit_pos - eye;
        let dist_to_exit = to_exit.length();
        if dist_to_exit < 1.0 {
            return None;
        }
        let base_dir = to_exit * (1.0 / dist_to_exit);
        let tangent_perp_raw = out_dir_3d - base_dir * out_dir_3d.dot(base_dir);
        if tangent_perp_raw.length_sq() < 1e-8 {
            return None;
        }
        let tangent_perp = tangent_perp_raw.normalize();

        let max_deg = params.raycast_max_angle_deg.clamp(0.0, 85.0);
        let mut deg = RAYCAST_STEP_DEG;
        while deg <= max_deg + 1e-9 {
            let (sin_a, cos_a) = deg.to_radians().sin_cos();
            let probe_dir = (base_dir * cos_a + tangent_perp * sin_a).normalize();

            let mut best: Option<TransitionResult> = None;
            let mut best_ray_t = f64::MAX;

            for (di, dst) in self.displays.iter().enumerate() {
                if di == source_idx || !dst.is_visible {
                    continue;
                }
                // Fast ray-vs-bounding-sphere reject
                let oc = dst.bounding_center_mm - eye;
                let proj_t = oc.dot(probe_dir);
                let closest_dist_sq = oc.length_sq() - proj_t * proj_t;
                let r = dst.bounding_radius_mm;
                if proj_t < -r || closest_dist_sq > r * r {
                    continue;
                }

                if let Some(hit) = dst.surface.ray_intersect(eye, probe_dir, false) {
                    if hit.is_front_face && hit.distance_mm < best_ray_t {
                        best_ray_t = hit.distance_mm;
                        let dst_edge = nearest_edge_from_raw_uv(hit.u, hit.v);
                        let gap_mm = exit_pos.dist(hit.world_point_mm);
                        best = Some(build_result(
                            di,
                            dst,
                            hit.u,
                            hit.v,
                            dst_edge,
                            gap_mm,
                            TransitionMethod::ViewerRaycast,
                            params.entry_margin_px,
                        ));
                    }
                }
            }

            if best.is_some() {
                return best;
            }
            deg += RAYCAST_STEP_DEG;
        }

        None
    }
}

/// Checks whether two edges overlap by > 1 mm along the target edge axis, preventing
/// corner-only diagonal contacts from creating dihedral seams.
fn edges_have_positive_overlap(src: &PreparedEdge, dst: &PreparedEdge) -> bool {
    let align = src.axis_dir.dot(dst.axis_dir).abs();
    if align < 0.5 {
        return false;
    }
    let axis = dst.axis_dir;
    let s0 = (src.start - dst.start).dot(axis);
    let s1 = (src.end - dst.start).dot(axis);
    let src_min = s0.min(s1);
    let src_max = s0.max(s1);
    let dst_len = (dst.end - dst.start).dot(axis).abs();

    let overlap = src_max.min(dst_len) - src_min.max(0.0);
    overlap > MIN_SEAM_OVERLAP_MM
}

/// Returns which edge of a target display is closest to `(raw_u, raw_v)`.
#[inline]
fn nearest_edge_from_raw_uv(raw_u: f64, raw_v: f64) -> DisplayEdge {
    // Check overshoot first when outside [0, 1]
    let mut best_edge = DisplayEdge::Left;
    let mut max_out = -raw_u;
    if raw_u - 1.0 > max_out {
        max_out = raw_u - 1.0;
        best_edge = DisplayEdge::Right;
    }
    if -raw_v > max_out {
        max_out = -raw_v;
        best_edge = DisplayEdge::Top;
    }
    if raw_v - 1.0 > max_out {
        max_out = raw_v - 1.0;
        best_edge = DisplayEdge::Bottom;
    }
    if max_out > 0.0 {
        return best_edge;
    }

    let mut min_dist = raw_u;
    let mut edge = DisplayEdge::Left;
    if 1.0 - raw_u < min_dist {
        min_dist = 1.0 - raw_u;
        edge = DisplayEdge::Right;
    }
    if raw_v < min_dist {
        min_dist = raw_v;
        edge = DisplayEdge::Top;
    }
    if 1.0 - raw_v < min_dist {
        edge = DisplayEdge::Bottom;
    }
    edge
}

/// Rejects dihedral matches whose perpendicular overhang past the target edge's span
/// exceeds a tight bezel-based tolerance (~10–15 mm), avoiding corner-snapping on
/// mismatched-width neighbors (e.g., 344 mm ARZOPA above 243.4 mm Tab S8).
#[inline]
fn within_lateral_overhang(dst: &PreparedDisplay, dst_edge: DisplayEdge, raw_u: f64, raw_v: f64) -> bool {
    let (overhang_mm, tol_mm) = match dst_edge {
        DisplayEdge::Top | DisplayEdge::Bottom => {
            let over_u = if raw_u < 0.0 {
                -raw_u
            } else if raw_u > 1.0 {
                raw_u - 1.0
            } else {
                0.0
            };
            let max_bezel = dst.edge_bezel_mm(DisplayEdge::Left).max(dst.edge_bezel_mm(DisplayEdge::Right));
            let tol = (max_bezel + 4.0).clamp(6.0, MAX_LATERAL_OVERHANG_CAP_MM);
            (over_u * dst.surface.active_width_mm, tol)
        }
        DisplayEdge::Left | DisplayEdge::Right => {
            let over_v = if raw_v < 0.0 {
                -raw_v
            } else if raw_v > 1.0 {
                raw_v - 1.0
            } else {
                0.0
            };
            let max_bezel = dst.edge_bezel_mm(DisplayEdge::Top).max(dst.edge_bezel_mm(DisplayEdge::Bottom));
            let tol = (max_bezel + 4.0).clamp(6.0, MAX_LATERAL_OVERHANG_CAP_MM);
            (over_v * dst.surface.active_height_mm, tol)
        }
    };
    overhang_mm <= tol_mm
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn build_result(
    target_display_idx: usize,
    dst: &PreparedDisplay,
    raw_u: f64,
    raw_v: f64,
    entry_edge: DisplayEdge,
    gap_mm: f64,
    method: TransitionMethod,
    entry_margin_px: i32,
) -> TransitionResult {
    let u = raw_u.clamp(0.0, 1.0);
    let v = raw_v.clamp(0.0, 1.0);
    let r = dst.live_pixel_rect();
    let m = entry_margin_px.max(0);
    let min_x = r.x + m;
    let max_x = (r.x + r.width - 1 - m).max(min_x);
    let min_y = r.y + m;
    let max_y = (r.y + r.height - 1 - m).max(min_y);

    let (px_f, py_f) = dst.surface.uv_to_pixel_f64(u, v);
    let target_px_x = (px_f.round() as i32).clamp(min_x, max_x);
    let target_px_y = (py_f.round() as i32).clamp(min_y, max_y);

    TransitionResult {
        target_display_idx,
        target_px_x,
        target_px_y,
        target_u: u,
        target_v: v,
        entry_edge,
        gap_mm,
        method,
    }
}

/// Checks whether EITHER the raw exit point OR the velocity-projected crossing point
/// falls within `deadzone_px` of either corner on `exit_edge`.
/// Strictly monotonic: projection can only block/tighten, never loosen a raw block.
#[inline]
pub fn is_in_corner_deadzone(
    rect: PixelRect,
    exit_edge: DisplayEdge,
    raw_px: Vec2,
    projected_px: Vec2,
    deadzone_px: i32,
) -> bool {
    if deadzone_px <= 0 {
        return false;
    }
    let dz = deadzone_px as f64;
    point_in_edge_corner(rect, exit_edge, raw_px, dz)
        || point_in_edge_corner(rect, exit_edge, projected_px, dz)
}

#[inline]
fn point_in_edge_corner(rect: PixelRect, edge: DisplayEdge, pt: Vec2, dz: f64) -> bool {
    match edge {
        DisplayEdge::Left | DisplayEdge::Right => {
            let top = rect.y as f64;
            let bottom = (rect.y + rect.height) as f64;
            (pt.y - top).abs() < dz || (bottom - pt.y).abs() < dz
        }
        DisplayEdge::Top | DisplayEdge::Bottom => {
            let left = rect.x as f64;
            let right = (rect.x + rect.width) as f64;
            (pt.x - left).abs() < dz || (right - pt.x).abs() < dz
        }
    }
}

/// Non-test smoke helper invoked by `--self-test` verifying synthetic 3-display
/// `DihedralEdge`, lateral-overhang rejection, and `ViewerRaycast` round-trips.
pub fn self_test_transitions() -> Result<(), String> {
    use crate::desk::matcher::{LiveDisplay, MatchTier, MatchedDisplay};
    use crate::desk::schema::{
        BezelsMm, DesktopSpec, DisplayNode, DisplayPose, HardwareSpec, PhysicalSpec, PixelSize,
    };

    let make = |id: &str, rect: PixelRect, w: f64, h: f64, center: Vec3, quat: [f64; 4]| {
        MatchedDisplay {
            node: DisplayNode {
                id: id.into(),
                display_name: id.into(),
                color_tag_hex: "#FFFFFF".into(),
                is_visible: true,
                is_locked: false,
                hardware: HardwareSpec::default(),
                desktop: DesktopSpec {
                    pixel_rect: rect,
                    native_resolution: PixelSize {
                        width: rect.width,
                        height: rect.height,
                    },
                    dpi_scale: 1.5,
                    orientation_degrees: 0,
                    refresh_hz: 60.0,
                    is_primary: rect.x == 0 && rect.y == 0,
                },
                physical: PhysicalSpec {
                    active_width_mm: w,
                    active_height_mm: h,
                    diagonal_inches: 16.0,
                    bezels_mm: BezelsMm {
                        top: 6.0,
                        bottom: 12.0,
                        left: 6.0,
                        right: 6.0,
                    },
                    thickness_mm: 18.0,
                    curvature_radius_mm: None,
                    curvature_axis: "horizontal".into(),
                    size_source: "manual".into(),
                },
                pose: DisplayPose {
                    center_position_mm: center,
                    rotation_quat: quat,
                    euler_deg_hint: Default::default(),
                    pose_source: "photo_calibrated".into(),
                    calibration_rmse_mm: None,
                },
                mate_constraint: None,
            },
            live: LiveDisplay {
                gdi_device_name: r"\\.\DISPLAY1".into(),
                friendly_name: id.into(),
                monitor_device_path: String::new(),
                edid_fingerprint: id.into(),
                pixel_rect: rect,
                native_width: rect.width,
                native_height: rect.height,
                orientation_degrees: 0,
                is_primary: rect.x == 0 && rect.y == 0,
                is_virtual: false,
            },
            live_pixel_rect: rect,
            match_tier: MatchTier::EdidFingerprint,
            arrangement_drifted: false,
        }
    };

    let viewer = ViewerStage {
        eye_position_mm: Vec3::new(-28.649, 48.321, 646.327),
        orientation_quat: [-0.0695, -0.0464, 0.0019, 0.9965],
        head_radius_mm: 90.0,
        fov_horizontal_deg: 78.038,
        source: "photo_calibrated".into(),
    };
    let ne160 = make(
        "ne160",
        PixelRect { x: 0, y: 0, width: 2560, height: 1600 },
        344.0,
        215.0,
        Vec3::new(0.0, 0.0, 0.0),
        [0.0, 0.0, 0.0, 1.0],
    );
    let arzopa = make(
        "arzopa",
        PixelRect { x: -2560, y: 0, width: 2560, height: 1600 },
        344.0,
        215.0,
        Vec3::new(-351.2757, -4.9285, 51.2331),
        [-0.0121, 0.1413, 0.0137, 0.9898],
    );
    let tabs8 = make(
        "tabs8",
        PixelRect { x: -2560, y: 1600, width: 2560, height: 1600 },
        243.4,
        137.1,
        Vec3::new(-317.6662, -147.6426, 118.5763),
        [-0.5776, 0.1079, 0.0923, 0.8039],
    );
    let topo = PreparedTopology::from_matched(&viewer, &[ne160, arzopa, tabs8]);
    let params = TransitionParams::default();

    let left = topo
        .resolve_transition(0, 0.0, 0.5, Vec2::new(-1.0, 0.0), &params)
        .ok_or_else(|| "Dihedral NE160->ARZOPA failed".to_string())?;
    if left.target_display_idx != 1 || left.method != TransitionMethod::DihedralEdge {
        return Err(format!("Unexpected NE160->ARZOPA hit: {left:?}"));
    }
    let back = topo
        .resolve_transition(1, 1.0, left.target_v, Vec2::new(1.0, 0.0), &params)
        .ok_or_else(|| "Dihedral ARZOPA->NE160 failed".to_string())?;
    if back.target_display_idx != 0 || (back.target_v - 0.5).abs() > 0.05 {
        return Err(format!("Unexpected ARZOPA->NE160 roundtrip: {back:?}"));
    }
    let hinged = topo
        .resolve_transition(1, 0.5, 1.0, Vec2::new(0.0, 1.0), &params)
        .ok_or_else(|| "Dihedral ARZOPA->Tab S8 hinge failed".to_string())?;
    if hinged.target_display_idx != 2 || hinged.method != TransitionMethod::DihedralEdge {
        return Err(format!("Unexpected ARZOPA->Tab S8 hit: {hinged:?}"));
    }
    let no_ray = TransitionParams {
        raycast_fallback: false,
        ..Default::default()
    };
    if topo
        .resolve_transition(1, 0.05, 1.0, Vec2::new(0.0, 1.0), &no_ray)
        .is_some()
    {
        return Err("Expected lateral overhang outside Tab S8 to return None".to_string());
    }
    let ray = topo
        .resolve_transition(2, 1.0, 0.1, Vec2::new(1.0, -0.8), &params)
        .ok_or_else(|| "ViewerRaycast Tab S8->NE160 failed".to_string())?;
    if ray.method != TransitionMethod::ViewerRaycast {
        return Err(format!("Expected ViewerRaycast method, got {ray:?}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desk::matcher::{LiveDisplay, MatchTier};
    use crate::desk::math::Quat;
    use crate::desk::schema::{
        BezelsMm, DesktopSpec, DisplayNode, DisplayPose, HardwareSpec, PhysicalSpec, PixelSize,
    };
    use std::time::Instant;

    #[allow(clippy::too_many_arguments)]
    fn make_matched(
        id: &str,
        name: &str,
        rect: PixelRect,
        w_mm: f64,
        h_mm: f64,
        center: Vec3,
        quat: [f64; 4],
        curve_r: Option<f64>,
        curve_axis: &str,
    ) -> MatchedDisplay {
        let node = DisplayNode {
            id: id.into(),
            display_name: name.into(),
            color_tag_hex: "#FFFFFF".into(),
            is_visible: true,
            is_locked: false,
            hardware: HardwareSpec::default(),
            desktop: DesktopSpec {
                pixel_rect: rect,
                native_resolution: PixelSize {
                    width: rect.width,
                    height: rect.height,
                },
                dpi_scale: 1.5,
                orientation_degrees: 0,
                refresh_hz: 60.0,
                is_primary: rect.x == 0 && rect.y == 0,
            },
            physical: PhysicalSpec {
                active_width_mm: w_mm,
                active_height_mm: h_mm,
                diagonal_inches: 16.0,
                bezels_mm: BezelsMm {
                    top: 6.0,
                    bottom: 12.0,
                    left: 6.0,
                    right: 6.0,
                },
                thickness_mm: 18.0,
                curvature_radius_mm: curve_r,
                curvature_axis: curve_axis.into(),
                size_source: "manual".into(),
            },
            pose: DisplayPose {
                center_position_mm: center,
                rotation_quat: quat,
                euler_deg_hint: Default::default(),
                pose_source: "photo_calibrated".into(),
                calibration_rmse_mm: None,
            },
            mate_constraint: None,
        };
        let live = LiveDisplay {
            gdi_device_name: r"\\.\DISPLAY1".into(),
            friendly_name: name.into(),
            monitor_device_path: String::new(),
            edid_fingerprint: id.into(),
            pixel_rect: rect,
            native_width: rect.width,
            native_height: rect.height,
            orientation_degrees: 0,
            is_primary: rect.x == 0 && rect.y == 0,
            is_virtual: false,
        };
        MatchedDisplay {
            node,
            live,
            live_pixel_rect: rect,
            match_tier: MatchTier::EdidFingerprint,
            arrangement_drifted: false,
        }
    }

    fn real_three_display_topology() -> PreparedTopology {
        let viewer = ViewerStage {
            eye_position_mm: Vec3::new(-28.64925402478827, 48.32095907334548, 646.326530105852),
            orientation_quat: [
                -0.06951523302364485,
                -0.04646357093925338,
                0.001971457256357804,
                0.9964963032091628,
            ],
            head_radius_mm: 90.0,
            fov_horizontal_deg: 78.038,
            source: "photo_calibrated".into(),
        };
        let ne160 = make_matched(
            "ne160",
            "NE160QDM-NYM",
            PixelRect { x: 0, y: 0, width: 2560, height: 1600 },
            344.0,
            215.0,
            Vec3::new(0.0, 0.0, 0.0),
            [0.0, 0.0, 0.0, 1.0],
            None,
            "horizontal",
        );
        let arzopa = make_matched(
            "arzopa",
            "ARZOPA",
            PixelRect { x: -2560, y: 0, width: 2560, height: 1600 },
            344.0,
            215.0,
            Vec3::new(-351.2757388972404, -4.928537775766954, 51.233142384109755),
            [
                -0.012098623615134897,
                0.1413265749225148,
                0.013708610536140068,
                0.9897941687666475,
            ],
            None,
            "horizontal",
        );
        let tabs8 = make_matched(
            "tabs8",
            "Tab S8",
            PixelRect { x: -2560, y: 1600, width: 2560, height: 1600 },
            243.4,
            137.1,
            Vec3::new(-317.66619145586503, -147.64259852814376, 118.5763485861154),
            [
                -0.5776332243096405,
                0.10790501678149572,
                0.09229102955079588,
                0.8038524313526009,
            ],
            None,
            "horizontal",
        );
        PreparedTopology::from_matched(&viewer, &[ne160, arzopa, tabs8])
    }

    #[test]
    fn real_fixture_dihedral_seams_and_roundtrip_symmetry() {
        let topo = real_three_display_topology();
        let params = TransitionParams::default();

        // NE160QDM-NYM (0) left edge -> ARZOPA (1) right edge at top, mid, bottom
        for v in [0.15, 0.5, 0.85] {
            let hit = topo
                .resolve_transition(0, 0.0, v, Vec2::new(-1.0, 0.0), &params)
                .expect("NE160 left should cross to ARZOPA right");
            assert_eq!(hit.target_display_idx, 1);
            assert_eq!(hit.method, TransitionMethod::DihedralEdge);
            assert!(hit.target_u > 0.98);
            assert!(
                (hit.target_v - v).abs() < 0.06,
                "expected vertical continuity near v={v}, got {}",
                hit.target_v
            );

            // Reverse round-trip ARZOPA -> NE160
            let back = topo
                .resolve_transition(1, 1.0, hit.target_v, Vec2::new(1.0, 0.0), &params)
                .expect("ARZOPA right should cross back to NE160 left");
            assert_eq!(back.target_display_idx, 0);
            assert_eq!(back.method, TransitionMethod::DihedralEdge);
            assert!((back.target_v - v).abs() < 0.05);
        }

        // ARZOPA (1) bottom edge -> Tab S8 (2) top edge along hinged seam (edgeSlideMm ≈ 10 mm)
        let down = topo
            .resolve_transition(1, 0.5, 1.0, Vec2::new(0.0, 1.0), &params)
            .expect("ARZOPA bottom center should cross to Tab S8 top");
        assert_eq!(down.target_display_idx, 2);
        assert_eq!(down.method, TransitionMethod::DihedralEdge);
        assert_eq!(down.entry_edge, DisplayEdge::Top);
        assert!(down.target_v < 0.02);
        // Because Tab S8 is narrower (243.4 mm) and slid right ~10 mm, landing u should be near center-left,
        // NOT equal to raw 0.5.
        assert!(down.target_u > 0.2 && down.target_u < 0.7, "got u={}", down.target_u);

        let up = topo
            .resolve_transition(2, down.target_u, 0.0, Vec2::new(0.0, -1.0), &params)
            .expect("Tab S8 top should cross back to ARZOPA bottom");
        assert_eq!(up.target_display_idx, 1);
        assert_eq!(up.method, TransitionMethod::DihedralEdge);
        assert!((up.target_u - 0.5).abs() < 0.05, "roundtrip u={} vs 0.5", up.target_u);
    }

    #[test]
    fn arzopa_lateral_overhang_rejects_dihedral_corner_snap() {
        let topo = real_three_display_topology();
        let params = TransitionParams {
            raycast_fallback: false,
            ..Default::default()
        };
        // u=0.05 on 344 mm ARZOPA is ~155 mm left of center, well outside 243.4 mm Tab S8!
        let res = topo.resolve_transition(1, 0.05, 1.0, Vec2::new(0.0, 1.0), &params);
        assert!(
            res.is_none(),
            "expected None outside narrower Tab S8 span, got {res:?}"
        );
    }

    #[test]
    fn tabs8_right_edge_raycasts_to_ne160_when_enabled() {
        let topo = real_three_display_topology();
        // Enabled with default 35 deg cone: exits Tab S8 right edge toward NE160
        let hit = topo.resolve_transition(
            2,
            1.0,
            0.25,
            Vec2::new(1.0, -0.35),
            &TransitionParams {
                raycast_fallback: true,
                raycast_max_angle_deg: 35.0,
                ..Default::default()
            },
        );
        if let Some(h) = hit {
            assert_eq!(h.target_display_idx, 0);
            assert_eq!(h.method, TransitionMethod::ViewerRaycast);
        } else {
            // Depending on exact 3D gap, a steeper upward-right vector must hit NE160.
            let h2 = topo
                .resolve_transition(
                    2,
                    1.0,
                    0.1,
                    Vec2::new(1.0, -0.8),
                    &TransitionParams {
                        raycast_fallback: true,
                        raycast_max_angle_deg: 35.0,
                        ..Default::default()
                    },
                )
                .expect("expected viewer raycast from Tab S8 upper-right to NE160");
            assert_eq!(h2.target_display_idx, 0);
            assert_eq!(h2.method, TransitionMethod::ViewerRaycast);
        }

        // Disabled raycast must return None for an air gap
        let off = topo.resolve_transition(
            2,
            1.0,
            0.1,
            Vec2::new(1.0, -0.8),
            &TransitionParams {
                max_edge_gap_mm: 5.0,
                raycast_fallback: false,
                ..Default::default()
            },
        );
        assert!(off.is_none());

        // Tiny cone must also return None when gap exceeds angle
        let tiny = topo.resolve_transition(
            2,
            1.0,
            0.1,
            Vec2::new(1.0, -0.8),
            &TransitionParams {
                max_edge_gap_mm: 5.0,
                raycast_fallback: true,
                raycast_max_angle_deg: 1.0,
                ..Default::default()
            },
        );
        assert!(tiny.is_none());
    }

    #[test]
    fn corner_only_diagonal_produces_no_dihedral_seam_and_deadzone_blocks_flicks() {
        let viewer = ViewerStage {
            eye_position_mm: Vec3::new(0.0, 0.0, 700.0),
            ..Default::default()
        };
        let a = make_matched(
            "a", "A",
            PixelRect { x: 0, y: 0, width: 1920, height: 1080 },
            400.0, 225.0,
            Vec3::new(-200.0, 112.5, 0.0),
            [0.0, 0.0, 0.0, 1.0],
            None, "horizontal",
        );
        let b = make_matched(
            "b", "B",
            PixelRect { x: 1920, y: 1080, width: 1920, height: 1080 },
            400.0, 225.0,
            Vec3::new(200.0, -112.5, 0.0),
            [0.0, 0.0, 0.0, 1.0],
            None, "horizontal",
        );
        let topo = PreparedTopology::from_matched(&viewer, &[a, b]);
        assert!(!topo.has_positive_edge_overlap(0, DisplayEdge::Right, 1, DisplayEdge::Left));
        assert!(!topo.has_positive_edge_overlap(0, DisplayEdge::Bottom, 1, DisplayEdge::Top));

        let res = topo.resolve_transition(
            0, 1.0, 1.0, Vec2::new(1.0, 1.0),
            &TransitionParams { raycast_fallback: false, ..Default::default() },
        );
        assert!(res.is_none());

        // Projected corner deadzone blocks fast flicks into the corner and never loosens raw block.
        let r = PixelRect { x: 0, y: 0, width: 1920, height: 1080 };
        assert!(is_in_corner_deadzone(
            r, DisplayEdge::Right, Vec2::new(1919.0, 40.0), Vec2::new(1919.0, 10.0), 24
        ));
        assert!(is_in_corner_deadzone(
            r, DisplayEdge::Right, Vec2::new(1919.0, 10.0), Vec2::new(1919.0, 200.0), 24
        ));
        assert!(!is_in_corner_deadzone(
            r, DisplayEdge::Right, Vec2::new(1919.0, 500.0), Vec2::new(1919.0, 510.0), 24
        ));
    }

    #[test]
    fn curved_ultrawide_plus_flat_vertical_side_supports_dihedral_and_raycast() {
        let viewer = ViewerStage {
            eye_position_mm: Vec3::new(0.0, 0.0, 650.0),
            ..Default::default()
        };
        let uw = make_matched(
            "uw", "34\" 1500R",
            PixelRect { x: 0, y: 0, width: 3440, height: 1440 },
            797.0, 334.0,
            Vec3::new(0.0, 0.0, 0.0),
            [0.0, 0.0, 0.0, 1.0],
            Some(1500.0), "horizontal",
        );
        let right_edge_pt = SurfaceModel::new(
            uw.live_pixel_rect, 797.0, 334.0, uw.node.physical.bezels_mm,
            Vec3::ZERO, [0.0, 0.0, 0.0, 1.0], Curvature::Horizontal(1500.0),
        )
        .uv_to_world(1.0, 0.5)
        .position_mm;

        let side_q = Quat::from_axis_angle(Vec3::UNIT_Y, -0.35);
        let side = make_matched(
            "side", "Vertical 24\"",
            PixelRect { x: 3440, y: -200, width: 1080, height: 1920 },
            300.0, 530.0,
            right_edge_pt + Vec3::new(165.0, 0.0, 55.0),
            [side_q.x, side_q.y, side_q.z, side_q.w],
            None, "vertical",
        );

        let topo = PreparedTopology::from_matched(&viewer, &[uw, side]);
        let hit = topo
            .resolve_transition(0, 1.0, 0.5, Vec2::new(1.0, 0.0), &TransitionParams::default())
            .expect("curved ultrawide right should transition to side monitor");
        assert_eq!(hit.target_display_idx, 1);
        assert_eq!(hit.method, TransitionMethod::DihedralEdge);

        // Force raycast fallback with tiny dihedral gap limit
        let rc = topo
            .resolve_transition(
                0, 1.0, 0.5, Vec2::new(1.0, 0.0),
                &TransitionParams { max_edge_gap_mm: 1.0, raycast_fallback: true, ..Default::default() },
            )
            .expect("raycast fallback should reach angled side monitor");
        assert_eq!(rc.target_display_idx, 1);
        assert_eq!(rc.method, TransitionMethod::ViewerRaycast);
    }

    #[test]
    fn hot_path_resolve_transition_latency() {
        let topo = real_three_display_topology();
        let params = TransitionParams::default();
        let iters = 10_000usize;
        let start = Instant::now();
        let mut hits = 0usize;
        for i in 0..iters {
            let v = 0.2 + ((i % 60) as f64) * 0.01;
            if topo.resolve_transition(0, 0.0, v, Vec2::new(-1.0, 0.0), &params).is_some() {
                hits += 1;
            }
        }
        let elapsed = start.elapsed();
        assert_eq!(hits, iters);
        let avg_us = elapsed.as_secs_f64() * 1_000_000.0 / iters as f64;
        assert!(avg_us < 25.0, "resolve_transition too slow: {avg_us:.2} us/call");
    }
}
