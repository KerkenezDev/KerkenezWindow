#![allow(dead_code)]

use crate::desk::schema::{BezelsMm, PixelRect, Vec3};
use std::ops::{Add, Mul, Neg, Sub};

const MIN_RAY_T: f64 = 1e-3;
const PARALLEL_EPS: f64 = 1e-6;

// ---------------------------------------------------------------------------
// Vec3 math & operator traits (extends schema::Vec3 directly)
// ---------------------------------------------------------------------------

impl Vec3 {
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };
    pub const UNIT_X: Self = Self {
        x: 1.0,
        y: 0.0,
        z: 0.0,
    };
    pub const UNIT_Y: Self = Self {
        x: 0.0,
        y: 1.0,
        z: 0.0,
    };
    pub const UNIT_Z: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 1.0,
    };

    #[inline]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub fn dot(self, rhs: Self) -> f64 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z
    }

    #[inline]
    pub fn cross(self, rhs: Self) -> Self {
        Self {
            x: self.y * rhs.z - self.z * rhs.y,
            y: self.z * rhs.x - self.x * rhs.z,
            z: self.x * rhs.y - self.y * rhs.x,
        }
    }

    #[inline]
    pub fn length_sq(self) -> f64 {
        self.dot(self)
    }

    #[inline]
    pub fn length(self) -> f64 {
        self.length_sq().sqrt()
    }

    #[inline]
    pub fn normalize(self) -> Self {
        let len = self.length();
        if len > 1e-12 {
            self * (1.0 / len)
        } else {
            Self::ZERO
        }
    }

    #[inline]
    pub fn dist_sq(self, rhs: Self) -> f64 {
        (self - rhs).length_sq()
    }

    #[inline]
    pub fn dist(self, rhs: Self) -> f64 {
        (self - rhs).length()
    }

    #[inline]
    pub fn lerp(self, rhs: Self, t: f64) -> Self {
        Self {
            x: self.x + (rhs.x - self.x) * t,
            y: self.y + (rhs.y - self.y) * t,
            z: self.z + (rhs.z - self.z) * t,
        }
    }
}

impl Add for Vec3 {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y, self.z + rhs.z)
    }
}

impl Sub for Vec3 {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y, self.z - rhs.z)
    }
}

impl Mul<f64> for Vec3 {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: f64) -> Self {
        Self::new(self.x * rhs, self.y * rhs, self.z * rhs)
    }
}

impl Neg for Vec3 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y, -self.z)
    }
}

// ---------------------------------------------------------------------------
// Vec2
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Vec2 {
    pub x: f64,
    pub y: f64,
}

impl Vec2 {
    #[inline]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    #[inline]
    pub fn dot(self, rhs: Self) -> f64 {
        self.x * rhs.x + self.y * rhs.y
    }

    #[inline]
    pub fn length_sq(self) -> f64 {
        self.dot(self)
    }

    #[inline]
    pub fn length(self) -> f64 {
        self.length_sq().sqrt()
    }

    #[inline]
    pub fn normalize(self) -> Self {
        let len = self.length();
        if len > 1e-12 {
            Self::new(self.x / len, self.y / len)
        } else {
            Self::new(0.0, 0.0)
        }
    }
}

// ---------------------------------------------------------------------------
// Unit Quaternion ([x, y, z, w] scalar-last)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quat {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

impl Quat {
    pub const IDENTITY: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
        w: 1.0,
    };

    #[inline]
    pub const fn new(x: f64, y: f64, z: f64, w: f64) -> Self {
        Self { x, y, z, w }
    }

    #[inline]
    pub fn from_array(q: [f64; 4]) -> Self {
        Self::new(q[0], q[1], q[2], q[3]).normalize()
    }

    #[inline]
    pub fn from_axis_angle(axis: Vec3, angle_rad: f64) -> Self {
        let n = axis.normalize();
        let half = angle_rad * 0.5;
        let (s, c) = half.sin_cos();
        Self::new(n.x * s, n.y * s, n.z * s, c).normalize()
    }

    #[inline]
    pub fn normalize(self) -> Self {
        let len = (self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w).sqrt();
        if len > 1e-12 && len.is_finite() {
            let inv = 1.0 / len;
            Self::new(self.x * inv, self.y * inv, self.z * inv, self.w * inv)
        } else {
            Self::IDENTITY
        }
    }

    #[inline]
    pub fn conjugate(self) -> Self {
        Self::new(-self.x, -self.y, -self.z, self.w)
    }

    #[inline]
    pub fn mul_quat(self, rhs: Self) -> Self {
        Self::new(
            self.w * rhs.x + self.x * rhs.w + self.y * rhs.z - self.z * rhs.y,
            self.w * rhs.y - self.x * rhs.z + self.y * rhs.w + self.z * rhs.x,
            self.w * rhs.z + self.x * rhs.y - self.y * rhs.x + self.z * rhs.w,
            self.w * rhs.w - self.x * rhs.x - self.y * rhs.y - self.z * rhs.z,
        )
    }

    #[inline]
    pub fn rotate(self, v: Vec3) -> Vec3 {
        let qv = Vec3::new(self.x, self.y, self.z);
        let t = qv.cross(v) * 2.0;
        v + t * self.w + qv.cross(t)
    }

    #[inline]
    pub fn rotate_inv(self, v: Vec3) -> Vec3 {
        self.conjugate().rotate(v)
    }
}

impl Default for Quat {
    fn default() -> Self {
        Self::IDENTITY
    }
}

// ---------------------------------------------------------------------------
// Surface Types & Edge Helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayEdge {
    Left = 0,
    Right = 1,
    Top = 2,
    Bottom = 3,
}

impl DisplayEdge {
    pub const ALL: [Self; 4] = [Self::Left, Self::Right, Self::Top, Self::Bottom];

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[inline]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }

    #[inline]
    pub const fn outward_dir_uv(self) -> Vec2 {
        match self {
            Self::Left => Vec2::new(-1.0, 0.0),
            Self::Right => Vec2::new(1.0, 0.0),
            Self::Top => Vec2::new(0.0, -1.0),
            Self::Bottom => Vec2::new(0.0, 1.0),
        }
    }

    /// Classifies which display edge a normalized `(u, v)` point belongs to,
    /// using `dir_uv` as tie-breaker near corners or interior points.
    #[inline]
    pub fn from_uv_and_dir(u: f64, v: f64, dir_uv: Vec2) -> Self {
        let d_left = u.abs();
        let d_right = (1.0 - u).abs();
        let d_top = v.abs();
        let d_bottom = (1.0 - v).abs();

        // If outside [0, 1], pick the edge with the largest overshoot.
        let mut best_edge = Self::Left;
        let mut max_out = -u;
        if u - 1.0 > max_out {
            max_out = u - 1.0;
            best_edge = Self::Right;
        }
        if -v > max_out {
            max_out = -v;
            best_edge = Self::Top;
        }
        if v - 1.0 > max_out {
            max_out = v - 1.0;
            best_edge = Self::Bottom;
        }
        if max_out > 1e-4 {
            return best_edge;
        }

        // Otherwise pick nearest edge weighted slightly by outward direction.
        let mut best_score = f64::MAX;
        let mut chosen = Self::Left;
        let candidates = [
            (Self::Left, d_left, -dir_uv.x),
            (Self::Right, d_right, dir_uv.x),
            (Self::Top, d_top, -dir_uv.y),
            (Self::Bottom, d_bottom, dir_uv.y),
        ];
        for (edge, dist, align) in candidates {
            let penalty = if align < -0.1 { 0.25 } else { 0.0 };
            let score = dist + penalty;
            if score < best_score {
                best_score = score;
                chosen = edge;
            }
        }
        chosen
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Curvature {
    Flat,
    Horizontal(f64),
    Vertical(f64),
}

impl Curvature {
    pub fn from_spec(radius_mm: Option<f64>, axis: &str) -> Self {
        match radius_mm {
            Some(r) if r.is_finite() && r > 1.0 => {
                if axis.eq_ignore_ascii_case("vertical") {
                    Self::Vertical(r)
                } else {
                    Self::Horizontal(r)
                }
            }
            _ => Self::Flat,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceSample {
    pub position_mm: Vec3,
    pub normal: Vec3,
    pub tang_u: Vec3,
    pub tang_v: Vec3,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RayHit {
    pub distance_mm: f64,
    pub world_point_mm: Vec3,
    pub world_normal: Vec3,
    pub u: f64,
    pub v: f64,
    pub is_front_face: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceProjection {
    pub world_point_mm: Vec3,
    pub raw_u: f64,
    pub raw_v: f64,
    pub clamped_u: f64,
    pub clamped_v: f64,
    pub distance_mm: f64,
}

pub const EDGE_POLYLINE_SAMPLES: usize = 9;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreparedEdge {
    pub edge: DisplayEdge,
    pub points: [Vec3; EDGE_POLYLINE_SAMPLES],
    pub start: Vec3,
    pub end: Vec3,
    pub midpoint: Vec3,
    pub axis_dir: Vec3,
    pub length_mm: f64,
    pub outward_dir_mid: Vec3,
    pub bezel_mm: f64,
}

// ---------------------------------------------------------------------------
// SurfaceModel — exact flat + horizontal/vertical cylindrical math
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceModel {
    pub pixel_rect: PixelRect,
    pub active_width_mm: f64,
    pub active_height_mm: f64,
    pub bezels_mm: BezelsMm,
    pub center_mm: Vec3,
    pub quat: Quat,
    pub inv_quat: Quat,
    pub curvature: Curvature,
}

impl SurfaceModel {
    pub fn new(
        pixel_rect: PixelRect,
        active_width_mm: f64,
        active_height_mm: f64,
        bezels_mm: BezelsMm,
        center_mm: Vec3,
        rotation_quat: [f64; 4],
        curvature: Curvature,
    ) -> Self {
        let quat = Quat::from_array(rotation_quat);
        Self {
            pixel_rect,
            active_width_mm,
            active_height_mm,
            bezels_mm,
            center_mm,
            quat,
            inv_quat: quat.conjugate(),
            curvature,
        }
    }

    #[inline]
    pub fn pixel_to_uv(&self, px_x: f64, px_y: f64) -> (f64, f64) {
        let w = self.pixel_rect.width.max(1) as f64;
        let h = self.pixel_rect.height.max(1) as f64;
        let u = (px_x - self.pixel_rect.x as f64) / w;
        let v = (px_y - self.pixel_rect.y as f64) / h;
        (u, v)
    }

    #[inline]
    pub fn uv_to_pixel_f64(&self, u: f64, v: f64) -> (f64, f64) {
        let w = self.pixel_rect.width.max(1) as f64;
        let h = self.pixel_rect.height.max(1) as f64;
        (
            self.pixel_rect.x as f64 + u * w,
            self.pixel_rect.y as f64 + v * h,
        )
    }

    #[inline]
    pub fn local_arc_bounds(&self, include_bezels: bool) -> (f64, f64, f64, f64) {
        let hw = self.active_width_mm * 0.5;
        let hh = self.active_height_mm * 0.5;
        if include_bezels {
            (
                -hw - self.bezels_mm.left,
                hw + self.bezels_mm.right,
                -hh - self.bezels_mm.bottom,
                hh + self.bezels_mm.top,
            )
        } else {
            (-hw, hw, -hh, hh)
        }
    }

    #[inline]
    pub fn eval_local_arc_to_world(&self, s_x: f64, s_y: f64) -> SurfaceSample {
        let (local_pos, local_n, local_tu, local_tv) = match self.curvature {
            Curvature::Flat => (
                Vec3::new(s_x, s_y, 0.0),
                Vec3::UNIT_Z,
                Vec3::UNIT_X,
                Vec3::new(0.0, -1.0, 0.0),
            ),
            Curvature::Horizontal(r) => {
                let theta = s_x / r;
                let (sin_t, cos_t) = theta.sin_cos();
                (
                    Vec3::new(r * sin_t, s_y, r * (1.0 - cos_t)),
                    Vec3::new(-sin_t, 0.0, cos_t),
                    Vec3::new(cos_t, 0.0, sin_t),
                    Vec3::new(0.0, -1.0, 0.0),
                )
            }
            Curvature::Vertical(r) => {
                let phi = s_y / r;
                let (sin_p, cos_p) = phi.sin_cos();
                (
                    Vec3::new(s_x, r * sin_p, r * (1.0 - cos_p)),
                    Vec3::new(0.0, -sin_p, cos_p),
                    Vec3::UNIT_X,
                    Vec3::new(0.0, -cos_p, -sin_p),
                )
            }
        };

        SurfaceSample {
            position_mm: self.center_mm + self.quat.rotate(local_pos),
            normal: self.quat.rotate(local_n).normalize(),
            tang_u: self.quat.rotate(local_tu).normalize(),
            tang_v: self.quat.rotate(local_tv).normalize(),
        }
    }

    #[inline]
    pub fn uv_to_world(&self, u: f64, v: f64) -> SurfaceSample {
        let s_x = (u - 0.5) * self.active_width_mm;
        let s_y = (0.5 - v) * self.active_height_mm;
        self.eval_local_arc_to_world(s_x, s_y)
    }

    #[inline]
    pub fn desktop_px_to_world(&self, px_x: f64, px_y: f64) -> SurfaceSample {
        let (u, v) = self.pixel_to_uv(px_x, px_y);
        self.uv_to_world(u, v)
    }

    /// Evaluates a point along `edge` (`t` in `0.0..=1.0`, top-to-bottom for Left/Right, left-to-right for Top/Bottom)
    /// offset outward along the surface by `bezel_offset_mm`.
    #[inline]
    pub fn sample_edge_world(&self, edge: DisplayEdge, t: f64, bezel_offset_mm: f64) -> SurfaceSample {
        let hw = self.active_width_mm * 0.5;
        let hh = self.active_height_mm * 0.5;
        let (s_x, s_y) = match edge {
            DisplayEdge::Left => (-hw - bezel_offset_mm, hh - t * self.active_height_mm),
            DisplayEdge::Right => (hw + bezel_offset_mm, hh - t * self.active_height_mm),
            DisplayEdge::Top => (-hw + t * self.active_width_mm, hh + bezel_offset_mm),
            DisplayEdge::Bottom => (-hw + t * self.active_width_mm, -hh - bezel_offset_mm),
        };
        self.eval_local_arc_to_world(s_x, s_y)
    }

    pub fn build_prepared_edge(&self, edge: DisplayEdge) -> PreparedEdge {
        let mut points = [Vec3::ZERO; EDGE_POLYLINE_SAMPLES];
        let mut length_mm = 0.0;
        for i in 0..EDGE_POLYLINE_SAMPLES {
            let t = i as f64 / (EDGE_POLYLINE_SAMPLES - 1) as f64;
            let p = self.sample_edge_world(edge, t, 0.0).position_mm;
            points[i] = p;
            if i > 0 {
                length_mm += points[i - 1].dist(p);
            }
        }
        let start = points[0];
        let end = points[EDGE_POLYLINE_SAMPLES - 1];
        let mid_sample = self.sample_edge_world(edge, 0.5, 0.0);
        let out_uv = edge.outward_dir_uv();
        let outward_dir_mid = (mid_sample.tang_u * out_uv.x + mid_sample.tang_v * out_uv.y).normalize();
        let bezel_mm = match edge {
            DisplayEdge::Left => self.bezels_mm.left,
            DisplayEdge::Right => self.bezels_mm.right,
            DisplayEdge::Top => self.bezels_mm.top,
            DisplayEdge::Bottom => self.bezels_mm.bottom,
        };
        PreparedEdge {
            edge,
            points,
            start,
            end,
            midpoint: mid_sample.position_mm,
            axis_dir: (end - start).normalize(),
            length_mm,
            outward_dir_mid,
            bezel_mm,
        }
    }

    /// Inverse projects a world-space point onto this display's plane/cylinder,
    /// returning both unclamped `(raw_u, raw_v)` and clamped `[0, 1]` coordinates.
    #[inline]
    pub fn project_world_point(&self, world_pt: Vec3) -> SurfaceProjection {
        let local = self.inv_quat.rotate(world_pt - self.center_mm);
        let (raw_u, raw_v) = match self.curvature {
            Curvature::Flat => (
                local.x / self.active_width_mm + 0.5,
                0.5 - local.y / self.active_height_mm,
            ),
            Curvature::Horizontal(r) => {
                let theta = local.x.atan2(r - local.z);
                let s_x = r * theta;
                (
                    s_x / self.active_width_mm + 0.5,
                    0.5 - local.y / self.active_height_mm,
                )
            }
            Curvature::Vertical(r) => {
                let phi = local.y.atan2(r - local.z);
                let s_y = r * phi;
                (
                    local.x / self.active_width_mm + 0.5,
                    0.5 - s_y / self.active_height_mm,
                )
            }
        };
        let clamped_u = raw_u.clamp(0.0, 1.0);
        let clamped_v = raw_v.clamp(0.0, 1.0);
        let closest = self.uv_to_world(clamped_u, clamped_v).position_mm;
        SurfaceProjection {
            world_point_mm: closest,
            raw_u,
            raw_v,
            clamped_u,
            clamped_v,
            distance_mm: world_pt.dist(closest),
        }
    }

    /// Exact ray intersection against flat or cylindrical display surfaces.
    #[inline]
    pub fn ray_intersect(&self, origin_mm: Vec3, direction: Vec3, include_bezels: bool) -> Option<RayHit> {
        let dir_len = direction.length();
        if dir_len < 1e-8 {
            return None;
        }
        let ray_dir = direction * (1.0 / dir_len);
        let local_origin = self.inv_quat.rotate(origin_mm - self.center_mm);
        let local_dir = self.inv_quat.rotate(ray_dir);
        let (s_min_x, s_max_x, s_min_y, s_max_y) = self.local_arc_bounds(include_bezels);

        match self.curvature {
            Curvature::Flat => self.intersect_flat(local_origin, local_dir, s_min_x, s_max_x, s_min_y, s_max_y),
            Curvature::Horizontal(r) => {
                self.intersect_curved_horizontal(local_origin, local_dir, r, s_min_x, s_max_x, s_min_y, s_max_y)
            }
            Curvature::Vertical(r) => {
                self.intersect_curved_vertical(local_origin, local_dir, r, s_min_x, s_max_x, s_min_y, s_max_y)
            }
        }
    }

    #[inline]
    fn intersect_flat(
        &self,
        lo: Vec3,
        ld: Vec3,
        s_min_x: f64,
        s_max_x: f64,
        s_min_y: f64,
        s_max_y: f64,
    ) -> Option<RayHit> {
        if ld.z.abs() < PARALLEL_EPS {
            return None;
        }
        let t = -lo.z / ld.z;
        if t < MIN_RAY_T {
            return None;
        }
        let hit = lo + ld * t;
        if hit.x < s_min_x || hit.x > s_max_x || hit.y < s_min_y || hit.y > s_max_y {
            return None;
        }
        Some(self.build_hit(t, hit, Vec3::UNIT_Z, hit.x, hit.y, ld.z < 0.0))
    }

    #[inline]
    fn intersect_curved_horizontal(
        &self,
        lo: Vec3,
        ld: Vec3,
        r: f64,
        s_min_x: f64,
        s_max_x: f64,
        s_min_y: f64,
        s_max_y: f64,
    ) -> Option<RayHit> {
        let oz_r = lo.z - r;
        let a = ld.x * ld.x + ld.z * ld.z;
        let b = 2.0 * (lo.x * ld.x + oz_r * ld.z);
        let c = lo.x * lo.x + oz_r * oz_r - r * r;
        let (t1, t2) = solve_quadratic(a, b, c)?;
        for t in [t1, t2] {
            if t < MIN_RAY_T {
                continue;
            }
            let hit = lo + ld * t;
            if hit.y < s_min_y || hit.y > s_max_y {
                continue;
            }
            let theta = hit.x.atan2(r - hit.z);
            let s_x = r * theta;
            if s_x < s_min_x || s_x > s_max_x {
                continue;
            }
            let (sin_t, cos_t) = theta.sin_cos();
            let local_n = Vec3::new(-sin_t, 0.0, cos_t).normalize();
            let front = ld.dot(local_n) < 0.0;
            return Some(self.build_hit(t, hit, local_n, s_x, hit.y, front));
        }
        None
    }

    #[inline]
    fn intersect_curved_vertical(
        &self,
        lo: Vec3,
        ld: Vec3,
        r: f64,
        s_min_x: f64,
        s_max_x: f64,
        s_min_y: f64,
        s_max_y: f64,
    ) -> Option<RayHit> {
        let oz_r = lo.z - r;
        let a = ld.y * ld.y + ld.z * ld.z;
        let b = 2.0 * (lo.y * ld.y + oz_r * ld.z);
        let c = lo.y * lo.y + oz_r * oz_r - r * r;
        let (t1, t2) = solve_quadratic(a, b, c)?;
        for t in [t1, t2] {
            if t < MIN_RAY_T {
                continue;
            }
            let hit = lo + ld * t;
            if hit.x < s_min_x || hit.x > s_max_x {
                continue;
            }
            let phi = hit.y.atan2(r - hit.z);
            let s_y = r * phi;
            if s_y < s_min_y || s_y > s_max_y {
                continue;
            }
            let (sin_p, cos_p) = phi.sin_cos();
            let local_n = Vec3::new(0.0, -sin_p, cos_p).normalize();
            let front = ld.dot(local_n) < 0.0;
            return Some(self.build_hit(t, hit, local_n, hit.x, s_y, front));
        }
        None
    }

    #[inline]
    fn build_hit(
        &self,
        t: f64,
        local_hit: Vec3,
        local_normal: Vec3,
        s_x: f64,
        s_y: f64,
        is_front_face: bool,
    ) -> RayHit {
        RayHit {
            distance_mm: t,
            world_point_mm: self.center_mm + self.quat.rotate(local_hit),
            world_normal: self.quat.rotate(local_normal).normalize(),
            u: s_x / self.active_width_mm + 0.5,
            v: 0.5 - s_y / self.active_height_mm,
            is_front_face,
        }
    }

    pub fn compute_bounds(&self) -> (Vec3, f64, Vec3, Vec3) {
        let mut min_p = Vec3::new(f64::MAX, f64::MAX, f64::MAX);
        let mut max_p = Vec3::new(f64::MIN, f64::MIN, f64::MIN);
        for edge in DisplayEdge::ALL {
            for i in 0..EDGE_POLYLINE_SAMPLES {
                let t = i as f64 / (EDGE_POLYLINE_SAMPLES - 1) as f64;
                let p = self.sample_edge_world(edge, t, 0.0).position_mm;
                min_p.x = min_p.x.min(p.x);
                min_p.y = min_p.y.min(p.y);
                min_p.z = min_p.z.min(p.z);
                max_p.x = max_p.x.max(p.x);
                max_p.y = max_p.y.max(p.y);
                max_p.z = max_p.z.max(p.z);
            }
        }
        // Include bezel margin in bounding sphere/AABB for conservative rejection.
        let max_bezel = self
            .bezels_mm
            .left
            .max(self.bezels_mm.right)
            .max(self.bezels_mm.top)
            .max(self.bezels_mm.bottom)
            .max(0.0);
        let center = (min_p + max_p) * 0.5;
        let radius = center.dist(max_p) + max_bezel;
        let pad = Vec3::new(max_bezel, max_bezel, max_bezel);
        (center, radius, min_p - pad, max_p + pad)
    }
}

#[inline]
fn solve_quadratic(a: f64, b: f64, c: f64) -> Option<(f64, f64)> {
    if a.abs() < 1e-12 {
        if b.abs() < 1e-12 {
            return None;
        }
        let t = -c / b;
        return Some((t, t));
    }
    let disc = b * b - 4.0 * a * c;
    if disc < 0.0 {
        return None;
    }
    let sqrt_d = disc.sqrt();
    let inv = 0.5 / a;
    let mut t1 = (-b - sqrt_d) * inv;
    let mut t2 = (-b + sqrt_d) * inv;
    if t1 > t2 {
        std::mem::swap(&mut t1, &mut t2);
    }
    Some((t1, t2))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_model(curvature: Curvature, quat: [f64; 4], center: Vec3) -> SurfaceModel {
        SurfaceModel::new(
            PixelRect {
                x: 0,
                y: 0,
                width: 3440,
                height: 1440,
            },
            797.0,
            334.0,
            BezelsMm {
                top: 6.0,
                bottom: 12.0,
                left: 6.0,
                right: 6.0,
            },
            center,
            quat,
            curvature,
        )
    }

    #[test]
    fn vec3_and_quat_basic_identities() {
        let x = Vec3::UNIT_X;
        let y = Vec3::UNIT_Y;
        assert!((x.cross(y) - Vec3::UNIT_Z).length() < 1e-12);
        assert!(x.dot(y).abs() < 1e-12);

        let q = Quat::from_axis_angle(Vec3::UNIT_Y, std::f64::consts::FRAC_PI_2);
        let r = q.rotate(Vec3::UNIT_X);
        // Right-handed +90 deg around +Y maps +X -> -Z
        assert!((r - Vec3::new(0.0, 0.0, -1.0)).length() < 1e-12);
        let back = q.rotate_inv(r);
        assert!((back - Vec3::UNIT_X).length() < 1e-12);
    }

    #[test]
    fn flat_and_curved_forward_inverse_roundtrip() {
        let q = Quat::from_axis_angle(Vec3::new(0.2, 0.9, -0.1), 0.35);
        let q_arr = [q.x, q.y, q.z, q.w];
        let cases = [
            ("flat", Curvature::Flat),
            ("horiz_1500R", Curvature::Horizontal(1500.0)),
            ("vert_1000R", Curvature::Vertical(1000.0)),
        ];

        for (label, curv) in cases {
            let m = sample_model(curv, q_arr, Vec3::new(-120.0, 30.0, -450.0));
            for u in [0.05, 0.25, 0.5, 0.75, 0.95] {
                for v in [0.05, 0.3, 0.5, 0.7, 0.95] {
                    let s = m.uv_to_world(u, v);
                    let proj = m.project_world_point(s.position_mm);
                    assert!(
                        proj.distance_mm < 0.01,
                        "{label} roundtrip world err={} at ({u},{v})",
                        proj.distance_mm
                    );
                    let (px0, py0) = m.uv_to_pixel_f64(u, v);
                    let (px1, py1) = m.uv_to_pixel_f64(proj.clamped_u, proj.clamped_v);
                    assert!(
                        (px1 - px0).abs() < 0.5 && (py1 - py0).abs() < 0.5,
                        "{label} pixel err=({},{}) at ({u},{v})",
                        px1 - px0,
                        py1 - py0
                    );

                    // Verify ray from slightly in front hits the exact same surface point.
                    let eye = s.position_mm + s.normal * 600.0;
                    let hit = m
                        .ray_intersect(eye, s.position_mm - eye, false)
                        .expect("front ray must hit");
                    assert!(hit.is_front_face);
                    assert!(hit.world_point_mm.dist(s.position_mm) < 0.01);
                    assert!((hit.u - u).abs() < 1e-4 && (hit.v - v).abs() < 1e-4);
                }
            }
        }
    }
}
