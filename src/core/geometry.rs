use crate::core::layout::RectF;
use windows::Win32::Foundation::RECT;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RectI {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl RectI {
    pub fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }

    pub fn contains_pt(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    pub fn to_rectf(self) -> RectF {
        RectF::new(
            self.left as f32,
            self.top as f32,
            self.right as f32,
            self.bottom as f32,
        )
    }

    pub fn from_rectf(r: RectF) -> Self {
        Self {
            left: r.left.round() as i32,
            top: r.top.round() as i32,
            right: r.right.round() as i32,
            bottom: r.bottom.round() as i32,
        }
    }
}

impl From<RECT> for RectI {
    fn from(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

impl From<RectI> for RECT {
    fn from(r: RectI) -> Self {
        RECT {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

/// Difference between GetWindowRect and DWMWA_EXTENDED_FRAME_BOUNDS (>= 0 on each edge).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameInsets {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl FrameInsets {
    pub fn from_rects(window_rect: RectI, extended_bounds: RectI) -> Self {
        Self {
            left: (extended_bounds.left - window_rect.left).max(0),
            top: (extended_bounds.top - window_rect.top).max(0),
            right: (window_rect.right - extended_bounds.right).max(0),
            bottom: (window_rect.bottom - extended_bounds.bottom).max(0),
        }
    }
}

pub const TOP_BAR_HEIGHT_96: i32 = 36;

pub fn scale_for_dpi(px_at_96: i32, dpi: u32) -> i32 {
    if dpi == 0 {
        return px_at_96;
    }
    ((px_at_96 as i64 * dpi as i64 + 48) / 96) as i32
}

pub fn visible_to_outer_rect(visible: RectI, insets: FrameInsets) -> RectI {
    RectI {
        left: visible.left - insets.left,
        top: visible.top - insets.top,
        right: visible.right + insets.right,
        bottom: visible.bottom + insets.bottom,
    }
}

/// Computes a balanced, standalone floating group footprint centered on `work_area` (~78% size).
pub fn default_floating_bounds(work_area: RectI) -> RectI {
    let wa_w = work_area.width().max(480);
    let wa_h = work_area.height().max(360);
    let w = ((wa_w as f32) * 0.78).round() as i32;
    let h = ((wa_h as f32) * 0.78).round() as i32;
    let left = work_area.left + (wa_w - w) / 2;
    let top = work_area.top + (wa_h - h) / 2;
    RectI::new(left, top, left + w, top + h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_to_outer_compensates_dwm_insets() {
        let pane = RectI::new(100, 200, 900, 700);
        let insets = FrameInsets {
            left: 7,
            top: 0,
            right: 7,
            bottom: 7,
        };
        let outer = visible_to_outer_rect(pane, insets);
        assert_eq!(outer, RectI::new(93, 200, 907, 707));
    }

    #[test]
    fn default_floating_bounds_stays_inside_work_area_and_non_fullscreen() {
        let wa = RectI::new(0, 0, 1920, 1032);
        let fb = default_floating_bounds(wa);
        assert!(fb.left > wa.left && fb.right < wa.right);
        assert!(fb.top > wa.top && fb.bottom < wa.bottom);
        assert!(fb.width() < wa.width());
        assert!(fb.height() < wa.height());
    }
}
