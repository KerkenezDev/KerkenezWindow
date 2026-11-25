use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitAxis {
    /// Splits Left (first) and Right (second).
    Vertical,
    /// Splits Top (first) and Bottom (second).
    Horizontal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AspectClass {
    Standard,
    Ultrawide,
    Portrait,
}

impl AspectClass {
    pub fn from_dimensions(width: i32, height: i32) -> Self {
        if height <= 0 || width <= 0 {
            return Self::Standard;
        }
        let aspect = width as f32 / height as f32;
        if aspect >= 2.0 {
            Self::Ultrawide
        } else if aspect < 1.0 {
            Self::Portrait
        } else {
            Self::Standard
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum LayoutNode {
    Leaf {
        zone_id: usize,
    },
    Split {
        id: usize,
        axis: SplitAxis,
        ratio: f32,
        first: Box<LayoutNode>,
        second: Box<LayoutNode>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectF {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl RectF {
    pub fn new(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn width(self) -> f32 {
        (self.right - self.left).max(0.0)
    }

    pub fn height(self) -> f32 {
        (self.bottom - self.top).max(0.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZoneRect {
    pub zone_id: usize,
    pub rect: RectF,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Divider {
    pub split_id: usize,
    pub axis: SplitAxis,
    pub ratio: f32,
    pub container: RectF,
    /// Position of the split along its primary axis (x for Vertical, y for Horizontal).
    pub split_pos: f32,
    /// Span of the divider along the perpendicular axis.
    pub span_start: f32,
    pub span_end: f32,
    pub min_ratio: f32,
    pub max_ratio: f32,
}

#[derive(Debug, Clone)]
pub struct LayoutTemplate {
    pub id: &'static str,
    pub name: &'static str,
    pub _aspect_class: AspectClass,
    pub root: LayoutNode,
}

impl LayoutNode {
    pub fn zone_count(&self) -> usize {
        match self {
            LayoutNode::Leaf { .. } => 1,
            LayoutNode::Split { first, second, .. } => first.zone_count() + second.zone_count(),
        }
    }

    pub fn zone_ids(&self) -> Vec<usize> {
        let mut out = Vec::new();
        self.collect_zone_ids(&mut out);
        out
    }

    fn collect_zone_ids(&self, out: &mut Vec<usize>) {
        match self {
            LayoutNode::Leaf { zone_id } => out.push(*zone_id),
            LayoutNode::Split { first, second, .. } => {
                first.collect_zone_ids(out);
                second.collect_zone_ids(out);
            }
        }
    }

    pub fn compute_zones(&self, bounds: RectF) -> Vec<ZoneRect> {
        let mut out = Vec::new();
        self.collect_zones(bounds, &mut out);
        out
    }

    fn collect_zones(&self, bounds: RectF, out: &mut Vec<ZoneRect>) {
        match self {
            LayoutNode::Leaf { zone_id } => out.push(ZoneRect {
                zone_id: *zone_id,
                rect: bounds,
            }),
            LayoutNode::Split {
                axis,
                ratio,
                first,
                second,
                ..
            } => {
                let (r1, r2) = split_rect(bounds, *axis, *ratio);
                first.collect_zones(r1, out);
                second.collect_zones(r2, out);
            }
        }
    }

    pub fn compute_zones_with_mins<F: Fn(usize) -> (f32, f32)>(
        &self,
        bounds: RectF,
        pane_min: &F,
    ) -> Vec<ZoneRect> {
        let mut out = Vec::new();
        self.collect_zones_with_mins(bounds, pane_min, &mut out);
        out
    }

    fn collect_zones_with_mins<F: Fn(usize) -> (f32, f32)>(
        &self,
        bounds: RectF,
        pane_min: &F,
        out: &mut Vec<ZoneRect>,
    ) {
        match self {
            LayoutNode::Leaf { zone_id } => out.push(ZoneRect {
                zone_id: *zone_id,
                rect: bounds,
            }),
            LayoutNode::Split {
                axis,
                ratio,
                first,
                second,
                ..
            } => {
                let total = match axis {
                    SplitAxis::Vertical => bounds.width(),
                    SplitAxis::Horizontal => bounds.height(),
                }
                .max(1.0);
                let min_first = first.min_extent_with(*axis, pane_min);
                let min_second = second.min_extent_with(*axis, pane_min);
                let eff_r = effective_split_ratio(total, *ratio, min_first, min_second);
                let (r1, r2) = split_rect(bounds, *axis, eff_r);
                first.collect_zones_with_mins(r1, pane_min, out);
                second.collect_zones_with_mins(r2, pane_min, out);
            }
        }
    }

    /// Minimum size (width, height) required by the subtree so every leaf meets `pane_min(zone_id)`.
    pub fn min_container_size<F: Fn(usize) -> (i32, i32)>(&self, pane_min: &F) -> (i32, i32) {
        match self {
            LayoutNode::Leaf { zone_id } => {
                let (w, h) = pane_min(*zone_id);
                (w.max(120), h.max(80))
            }
            LayoutNode::Split {
                axis,
                first,
                second,
                ..
            } => {
                let (w1, h1) = first.min_container_size(pane_min);
                let (w2, h2) = second.min_container_size(pane_min);
                match axis {
                    SplitAxis::Vertical => (w1 + w2, h1.max(h2)),
                    SplitAxis::Horizontal => (w1.max(w2), h1 + h2),
                }
            }
        }
    }

    pub fn split_side_zones(&self, split_id: usize) -> Option<(Vec<usize>, Vec<usize>)> {
        match self {
            LayoutNode::Leaf { .. } => None,
            LayoutNode::Split {
                id,
                first,
                second,
                ..
            } => {
                if *id == split_id {
                    return Some((first.zone_ids(), second.zone_ids()));
                }
                first
                    .split_side_zones(split_id)
                    .or_else(|| second.split_side_zones(split_id))
            }
        }
    }

    /// Minimum size required along `axis` using per-leaf minimums.
    fn min_extent_with<F: Fn(usize) -> (f32, f32)>(&self, axis: SplitAxis, pane_min: &F) -> f32 {
        match self {
            LayoutNode::Leaf { zone_id } => {
                let (w, h) = pane_min(*zone_id);
                match axis {
                    SplitAxis::Vertical => w.max(80.0),
                    SplitAxis::Horizontal => h.max(60.0),
                }
            }
            LayoutNode::Split {
                axis: node_axis,
                first,
                second,
                ..
            } => {
                let a = first.min_extent_with(axis, pane_min);
                let b = second.min_extent_with(axis, pane_min);
                if *node_axis == axis {
                    a + b
                } else {
                    a.max(b)
                }
            }
        }
    }

    pub fn compute_dividers_with_mins<F: Fn(usize) -> (f32, f32)>(
        &self,
        bounds: RectF,
        pane_min: &F,
    ) -> Vec<Divider> {
        let mut out = Vec::new();
        self.collect_dividers_with(bounds, pane_min, &mut out);
        out
    }

    fn collect_dividers_with<F: Fn(usize) -> (f32, f32)>(
        &self,
        bounds: RectF,
        pane_min: &F,
        out: &mut Vec<Divider>,
    ) {
        if let LayoutNode::Split {
            id,
            axis,
            ratio,
            first,
            second,
        } = self
        {
            let total = match axis {
                SplitAxis::Vertical => bounds.width(),
                SplitAxis::Horizontal => bounds.height(),
            }
            .max(1.0);

            let min_first = first.min_extent_with(*axis, pane_min);
            let min_second = second.min_extent_with(*axis, pane_min);
            let mut min_ratio = (min_first / total).clamp(0.05, 0.95);
            let mut max_ratio = (1.0 - min_second / total).clamp(0.05, 0.95);
            if min_ratio > max_ratio {
                let mid = (min_first / (min_first + min_second).max(1.0)).clamp(0.05, 0.95);
                min_ratio = mid;
                max_ratio = mid;
            }

            let clamped = effective_split_ratio(total, *ratio, min_first, min_second);
            let (r1, r2) = split_rect(bounds, *axis, clamped);
            let (split_pos, span_start, span_end) = match axis {
                SplitAxis::Vertical => (r1.right, bounds.top, bounds.bottom),
                SplitAxis::Horizontal => (r1.bottom, bounds.left, bounds.right),
            };

            out.push(Divider {
                split_id: *id,
                axis: *axis,
                ratio: clamped,
                container: bounds,
                split_pos,
                span_start,
                span_end,
                min_ratio,
                max_ratio,
            });

            first.collect_dividers_with(r1, pane_min, out);
            second.collect_dividers_with(r2, pane_min, out);
        }
    }

    pub fn set_split_ratio(&mut self, split_id: usize, new_ratio: f32, min_ratio: f32, max_ratio: f32) -> bool {
        match self {
            LayoutNode::Leaf { .. } => false,
            LayoutNode::Split {
                id,
                ratio,
                first,
                second,
                ..
            } => {
                if *id == split_id {
                    *ratio = new_ratio.clamp(min_ratio, max_ratio);
                    return true;
                }
                first.set_split_ratio(split_id, new_ratio, min_ratio, max_ratio)
                    || second.set_split_ratio(split_id, new_ratio, min_ratio, max_ratio)
            }
        }
    }

    /// Removes a leaf zone from the tree, collapsing its parent split to the surviving sibling.
    /// Returns `None` if the removed leaf was the root itself.
    pub fn remove_zone(self, target_zone_id: usize) -> Option<Self> {
        match self {
            LayoutNode::Leaf { zone_id } => {
                if zone_id == target_zone_id {
                    None
                } else {
                    Some(LayoutNode::Leaf { zone_id })
                }
            }
            LayoutNode::Split {
                id,
                axis,
                ratio,
                first,
                second,
            } => {
                let first_res = first.remove_zone(target_zone_id);
                let second_res = second.remove_zone(target_zone_id);
                match (first_res, second_res) {
                    (None, Some(s)) => Some(s),
                    (Some(f), None) => Some(f),
                    (None, None) => None,
                    (Some(f), Some(s)) => Some(LayoutNode::Split {
                        id,
                        axis,
                        ratio,
                        first: Box::new(f),
                        second: Box::new(s),
                    }),
                }
            }
        }
    }
}

fn effective_split_ratio(total: f32, ratio: f32, min_first: f32, min_second: f32) -> f32 {
    let total = total.max(1.0);
    let sum = min_first + min_second;
    if total <= sum {
        return (min_first / sum.max(1.0)).clamp(0.05, 0.95);
    }
    let min_r = (min_first / total).clamp(0.05, 0.95);
    let max_r = (1.0 - min_second / total).clamp(0.05, 0.95);
    if min_r >= max_r {
        (min_first / sum.max(1.0)).clamp(0.05, 0.95)
    } else {
        ratio.clamp(min_r, max_r)
    }
}

fn split_rect(bounds: RectF, axis: SplitAxis, ratio: f32) -> (RectF, RectF) {
    let r = ratio.clamp(0.05, 0.95);
    match axis {
        SplitAxis::Vertical => {
            let mid = bounds.left + bounds.width() * r;
            (
                RectF::new(bounds.left, bounds.top, mid, bounds.bottom),
                RectF::new(mid, bounds.top, bounds.right, bounds.bottom),
            )
        }
        SplitAxis::Horizontal => {
            let mid = bounds.top + bounds.height() * r;
            (
                RectF::new(bounds.left, bounds.top, bounds.right, mid),
                RectF::new(bounds.left, mid, bounds.right, bounds.bottom),
            )
        }
    }
}

fn leaf(zone_id: usize) -> Box<LayoutNode> {
    Box::new(LayoutNode::Leaf { zone_id })
}

fn vsplit(id: usize, ratio: f32, first: Box<LayoutNode>, second: Box<LayoutNode>) -> LayoutNode {
    LayoutNode::Split {
        id,
        axis: SplitAxis::Vertical,
        ratio,
        first,
        second,
    }
}

fn hsplit(id: usize, ratio: f32, first: Box<LayoutNode>, second: Box<LayoutNode>) -> LayoutNode {
    LayoutNode::Split {
        id,
        axis: SplitAxis::Horizontal,
        ratio,
        first,
        second,
    }
}

pub fn templates_for_aspect(aspect: AspectClass) -> Vec<LayoutTemplate> {
    match aspect {
        AspectClass::Standard => vec![
            LayoutTemplate {
                id: "std_50_50",
                name: "50 / 50",
                _aspect_class: AspectClass::Standard,
                root: vsplit(0, 0.5, leaf(0), leaf(1)),
            },
            LayoutTemplate {
                id: "std_66_34",
                name: "66 / 34",
                _aspect_class: AspectClass::Standard,
                root: vsplit(0, 0.66, leaf(0), leaf(1)),
            },
            LayoutTemplate {
                id: "std_3col",
                name: "Three Columns",
                _aspect_class: AspectClass::Standard,
                root: vsplit(0, 1.0 / 3.0, leaf(0), Box::new(vsplit(1, 0.5, leaf(1), leaf(2)))),
            },
            LayoutTemplate {
                id: "std_50_stack",
                name: "50 + Right Stack",
                _aspect_class: AspectClass::Standard,
                root: vsplit(0, 0.5, leaf(0), Box::new(hsplit(1, 0.5, leaf(1), leaf(2)))),
            },
            LayoutTemplate {
                id: "std_66_stack",
                name: "66 + Right Stack",
                _aspect_class: AspectClass::Standard,
                root: vsplit(0, 0.66, leaf(0), Box::new(hsplit(1, 0.5, leaf(1), leaf(2)))),
            },
            LayoutTemplate {
                id: "std_2x2",
                name: "2x2 Grid",
                _aspect_class: AspectClass::Standard,
                root: vsplit(
                    0,
                    0.5,
                    Box::new(hsplit(1, 0.5, leaf(0), leaf(2))),
                    Box::new(hsplit(2, 0.5, leaf(1), leaf(3))),
                ),
            },
        ],
        AspectClass::Ultrawide => vec![
            LayoutTemplate {
                id: "uw_50_50",
                name: "50 / 50",
                _aspect_class: AspectClass::Ultrawide,
                root: vsplit(0, 0.5, leaf(0), leaf(1)),
            },
            LayoutTemplate {
                id: "uw_25_50_25",
                name: "25 / 50 / 25 Focus",
                _aspect_class: AspectClass::Ultrawide,
                root: vsplit(0, 0.25, leaf(0), Box::new(vsplit(1, 2.0 / 3.0, leaf(1), leaf(2)))),
            },
            LayoutTemplate {
                id: "uw_3col",
                name: "Three Columns",
                _aspect_class: AspectClass::Ultrawide,
                root: vsplit(0, 1.0 / 3.0, leaf(0), Box::new(vsplit(1, 0.5, leaf(1), leaf(2)))),
            },
            LayoutTemplate {
                id: "uw_60_stack",
                name: "60 + Right Stack",
                _aspect_class: AspectClass::Ultrawide,
                root: vsplit(0, 0.60, leaf(0), Box::new(hsplit(1, 0.5, leaf(1), leaf(2)))),
            },
            LayoutTemplate {
                id: "uw_25_50_stack",
                name: "25 / 50 / 25 Stack",
                _aspect_class: AspectClass::Ultrawide,
                root: vsplit(
                    0,
                    0.25,
                    leaf(0),
                    Box::new(vsplit(
                        1,
                        2.0 / 3.0,
                        leaf(1),
                        Box::new(hsplit(2, 0.5, leaf(2), leaf(3))),
                    )),
                ),
            },
            LayoutTemplate {
                id: "uw_4col",
                name: "Four Columns",
                _aspect_class: AspectClass::Ultrawide,
                root: vsplit(
                    0,
                    0.5,
                    Box::new(vsplit(1, 0.5, leaf(0), leaf(1))),
                    Box::new(vsplit(2, 0.5, leaf(2), leaf(3))),
                ),
            },
        ],
        AspectClass::Portrait => vec![
            LayoutTemplate {
                id: "pt_50_50",
                name: "50 / 50 Stack",
                _aspect_class: AspectClass::Portrait,
                root: hsplit(0, 0.5, leaf(0), leaf(1)),
            },
            LayoutTemplate {
                id: "pt_66_34",
                name: "66 / 34 Stack",
                _aspect_class: AspectClass::Portrait,
                root: hsplit(0, 0.66, leaf(0), leaf(1)),
            },
            LayoutTemplate {
                id: "pt_3row",
                name: "Three Rows",
                _aspect_class: AspectClass::Portrait,
                root: hsplit(0, 1.0 / 3.0, leaf(0), Box::new(hsplit(1, 0.5, leaf(1), leaf(2)))),
            },
            LayoutTemplate {
                id: "pt_top_2bot",
                name: "Top + 2 Bottom",
                _aspect_class: AspectClass::Portrait,
                root: hsplit(0, 0.55, leaf(0), Box::new(vsplit(1, 0.5, leaf(1), leaf(2)))),
            },
            LayoutTemplate {
                id: "pt_2x2",
                name: "2x2 Grid",
                _aspect_class: AspectClass::Portrait,
                root: hsplit(
                    0,
                    0.5,
                    Box::new(vsplit(1, 0.5, leaf(0), leaf(1))),
                    Box::new(vsplit(2, 0.5, leaf(2), leaf(3))),
                ),
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aspect_classification_works() {
        assert_eq!(AspectClass::from_dimensions(1920, 1080), AspectClass::Standard);
        assert_eq!(AspectClass::from_dimensions(2560, 1600), AspectClass::Standard);
        assert_eq!(AspectClass::from_dimensions(3440, 1440), AspectClass::Ultrawide);
        assert_eq!(AspectClass::from_dimensions(5120, 1440), AspectClass::Ultrawide);
        assert_eq!(AspectClass::from_dimensions(1080, 1920), AspectClass::Portrait);
    }

    #[test]
    fn all_templates_cover_unit_square_without_overlap() {
        let unit = RectF::new(0.0, 0.0, 1000.0, 1000.0);
        for class in [AspectClass::Standard, AspectClass::Ultrawide, AspectClass::Portrait] {
            let templates = templates_for_aspect(class);
            assert!(!templates.is_empty());
            for tmpl in templates {
                let zones = tmpl.root.compute_zones(unit);
                assert_eq!(zones.len(), tmpl.root.zone_count(), "{}", tmpl.id);
                let total_area: f32 = zones.iter().map(|z| z.rect.width() * z.rect.height()).sum();
                assert!(
                    (total_area - 1_000_000.0).abs() < 1.0,
                    "{} area mismatch: {}",
                    tmpl.id,
                    total_area
                );
                // Check non-overlapping pairs
                for i in 0..zones.len() {
                    for j in (i + 1)..zones.len() {
                        let a = zones[i].rect;
                        let b = zones[j].rect;
                        let ox = (a.right.min(b.right) - a.left.max(b.left)).max(0.0);
                        let oy = (a.bottom.min(b.bottom) - a.top.max(b.top)).max(0.0);
                        assert!(ox * oy < 0.1, "{} zones {} and {} overlap", tmpl.id, i, j);
                    }
                }
            }
        }
    }

    #[test]
    fn divider_clamping_respects_per_pane_minimums() {
        let mut tree = templates_for_aspect(AspectClass::Standard)[4].root.clone(); // 66 + Right Stack
        let bounds = RectF::new(0.0, 0.0, 1000.0, 800.0);
        let divs = tree.compute_dividers_with_mins(bounds, &|zid| {
            if zid == 0 {
                (380.0, 260.0)
            } else {
                (260.0, 180.0)
            }
        });
        assert_eq!(divs.len(), 2);
        let d0 = divs[0];
        assert!(d0.min_ratio >= 0.38 - 1e-4);
        assert!(d0.max_ratio <= 0.74 + 1e-4);

        assert!(tree.set_split_ratio(0, 0.99, d0.min_ratio, d0.max_ratio));
        let zones = tree.compute_zones(bounds);
        for z in zones {
            let (mw, mh) = if z.zone_id == 0 { (380.0, 260.0) } else { (260.0, 180.0) };
            assert!(z.rect.width() >= mw - 1.0);
            assert!(z.rect.height() >= mh - 1.0);
        }

        let (min_w, min_h) = tree.min_container_size(&|zid| {
            if zid == 0 { (380, 260) } else { (260, 180) }
        });
        assert!(min_w >= 380 + 260);
        assert!(min_h >= 180 * 2);
    }

    #[test]
    fn remove_zone_collapses_split_cleanly() {
        let tree = templates_for_aspect(AspectClass::Standard)[4].root.clone(); // 3 zones: 0, 1, 2
        let after_one = tree.remove_zone(1).expect("should keep 2 zones");
        assert_eq!(after_one.zone_ids(), vec![0, 2]);
        let after_two = after_one.remove_zone(2).expect("should keep 1 zone");
        assert_eq!(after_two.zone_ids(), vec![0]);
        assert!(after_two.remove_zone(0).is_none());
    }

    #[test]
    fn shrink_down_to_true_sum_minimums_preserves_every_pane_min() {
        let tree = templates_for_aspect(AspectClass::Standard)[4].root.clone(); // std_66_stack
        let mins_i32 = |zid: usize| match zid {
            0 => (300, 200),
            1 => (260, 180),
            _ => (220, 140),
        };
        let mins_f32 = |zid: usize| {
            let (w, h) = mins_i32(zid);
            (w as f32, h as f32)
        };
        let (min_w, min_h) = tree.min_container_size(&mins_i32);
        assert_eq!((min_w, min_h), (560, 320));

        for (w, h) in [(1500.0, 840.0), (800.0, 500.0), (560.0, 320.0)] {
            let zones = tree.compute_zones_with_mins(RectF::new(0.0, 0.0, w, h), &mins_f32);
            assert_eq!(zones.len(), 3);
            for z in zones {
                let (mw, mh) = mins_f32(z.zone_id);
                assert!(
                    z.rect.width() >= mw - 1.0,
                    "at {}x{} zone {} width {} < {}",
                    w,
                    h,
                    z.zone_id,
                    z.rect.width(),
                    mw
                );
                assert!(
                    z.rect.height() >= mh - 1.0,
                    "at {}x{} zone {} height {} < {}",
                    w,
                    h,
                    z.zone_id,
                    z.rect.height(),
                    mh
                );
            }
        }
    }
}
