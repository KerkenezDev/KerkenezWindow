use crate::core::config::CursorBridgeConfig;
use crate::cursor::guards::{
    is_cursor_confined_live, is_injected_event, is_touch_or_pen_promoted,
};
use crate::desk::math::{DisplayEdge, Vec2};
use crate::desk::schema::PixelRect;
use crate::desk::transition::{is_in_corner_deadzone, PreparedTopology, TransitionParams};
use crate::sys::drag_hook::is_window_drag_active;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Instant;
use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetCursorPos, GetMessageW, PostThreadMessageW,
    SetCursorPos, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HHOOK,
    MSLLHOOKSTRUCT, MSG, WH_MOUSE_LL, WM_MOUSEMOVE, WM_QUIT,
};

const EDGE_HIT_MARGIN_PX: i32 = 1;
const MIN_EDGE_PUSH_VEL_PX_PER_SEC: f64 = 25.0;
const BOUNCE_COOLDOWN_US: u64 = 40_000;
const PENDING_WARP_TTL_US: u64 = 80_000;
const PENDING_CLAMP_TTL_US: u64 = 35_000;
const VELOCITY_RESET_IDLE_US: u64 = 150_000;
const UIPI_BACKOFF_US: u64 = 250_000;
const SELF_WARP_TOL_PX: i32 = 2;

pub struct AtomicBridgeConfig {
    pub active_enabled: AtomicBool,
    max_edge_gap_mm_bits: AtomicU64,
    raycast_fallback: AtomicBool,
    raycast_max_angle_deg_bits: AtomicU64,
    corner_deadzone_px: AtomicI32,
    bridge_while_dragging: AtomicBool,
}

impl AtomicBridgeConfig {
    pub fn from_config(cfg: &CursorBridgeConfig) -> Self {
        Self {
            active_enabled: AtomicBool::new(false),
            max_edge_gap_mm_bits: AtomicU64::new(cfg.max_edge_gap_mm.clamp(10.0, 250.0).to_bits()),
            raycast_fallback: AtomicBool::new(cfg.raycast_fallback),
            raycast_max_angle_deg_bits: AtomicU64::new(
                cfg.raycast_max_angle_deg.clamp(1.0, 80.0).to_bits(),
            ),
            corner_deadzone_px: AtomicI32::new(cfg.corner_deadzone_px.clamp(0, 120)),
            bridge_while_dragging: AtomicBool::new(cfg.bridge_while_dragging),
        }
    }

    pub fn update(&self, cfg: &CursorBridgeConfig) {
        self.max_edge_gap_mm_bits
            .store(cfg.max_edge_gap_mm.clamp(10.0, 250.0).to_bits(), Ordering::Relaxed);
        self.raycast_fallback
            .store(cfg.raycast_fallback, Ordering::Relaxed);
        self.raycast_max_angle_deg_bits.store(
            cfg.raycast_max_angle_deg.clamp(1.0, 80.0).to_bits(),
            Ordering::Relaxed,
        );
        self.corner_deadzone_px
            .store(cfg.corner_deadzone_px.clamp(0, 120), Ordering::Relaxed);
        self.bridge_while_dragging
            .store(cfg.bridge_while_dragging, Ordering::Relaxed);
    }

    #[inline]
    pub fn load_params(&self) -> (TransitionParams, bool) {
        let params = TransitionParams {
            max_edge_gap_mm: f64::from_bits(self.max_edge_gap_mm_bits.load(Ordering::Relaxed)),
            raycast_fallback: self.raycast_fallback.load(Ordering::Relaxed),
            raycast_max_angle_deg: f64::from_bits(
                self.raycast_max_angle_deg_bits.load(Ordering::Relaxed),
            ),
            corner_deadzone_px: self.corner_deadzone_px.load(Ordering::Relaxed),
            entry_margin_px: 2,
        };
        let bridge_while_dragging = self.bridge_while_dragging.load(Ordering::Relaxed);
        (params, bridge_while_dragging)
    }
}

pub struct SharedBridgeState {
    pub topology: RwLock<Option<Arc<PreparedTopology>>>,
    pub config: AtomicBridgeConfig,
}

impl SharedBridgeState {
    pub fn new(cfg: &CursorBridgeConfig) -> Self {
        Self {
            topology: RwLock::new(None),
            config: AtomicBridgeConfig::from_config(cfg),
        }
    }

    pub fn swap_topology(&self, topo: Option<Arc<PreparedTopology>>) {
        if let Ok(mut guard) = self.topology.write() {
            *guard = topo;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookDecision {
    PassThrough,
    Warp { x: i32, y: i32, is_clamp: bool },
}

pub struct HookProcessor {
    last_pt: Option<(i32, i32)>,
    last_time_us: u64,
    last_display_idx: Option<usize>,
    vx_px_s: f64,
    vy_px_s: f64,
    last_warp_us: u64,
    last_warp_display: Option<usize>,
    last_warp_entry_edge: Option<DisplayEdge>,
    pending_warp: Option<(i32, i32, u64)>,
    uipi_backoff_until_us: u64,
}

impl Default for HookProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl HookProcessor {
    pub fn new() -> Self {
        Self {
            last_pt: None,
            last_time_us: 0,
            last_display_idx: None,
            vx_px_s: 0.0,
            vy_px_s: 0.0,
            last_warp_us: 0,
            last_warp_display: None,
            last_warp_entry_edge: None,
            pending_warp: None,
            uipi_backoff_until_us: 0,
        }
    }

    pub fn note_uipi_failure(&mut self, now_us: u64) {
        self.pending_warp = None;
        self.uipi_backoff_until_us = now_us.saturating_add(UIPI_BACKOFF_US);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn process_move(
        &mut self,
        pt_x: i32,
        pt_y: i32,
        flags: u32,
        extra_info: usize,
        now_us: u64,
        topology: &PreparedTopology,
        params: &TransitionParams,
        bridge_while_dragging: bool,
        drag_active: bool,
        confined: bool,
    ) -> HookDecision {
        // 1. Filter injected events and Windows touch/pen promoted pointer events.
        if is_injected_event(flags) || is_touch_or_pen_promoted(extra_info) {
            return HookDecision::PassThrough;
        }

        let curr_display = find_display_containing(topology, pt_x, pt_y);

        // 2. Self-warp suppression (SetCursorPos does not reliably set LLMHF_INJECTED).
        if let Some((wx, wy, expires_us)) = self.pending_warp {
            if now_us <= expires_us {
                if (pt_x - wx).abs() <= SELF_WARP_TOL_PX && (pt_y - wy).abs() <= SELF_WARP_TOL_PX {
                    self.pending_warp = None;
                    self.sync_cursor(pt_x, pt_y, now_us, curr_display, true);
                    return HookDecision::PassThrough;
                }
            } else {
                self.pending_warp = None;
            }
        }

        // Update EMA velocity before deciding crossing.
        let prev_pt = self.last_pt;
        let prev_display = self.last_display_idx;
        let (dx, dy) = match prev_pt {
            Some((px, py)) => ((pt_x - px) as f64, (pt_y - py) as f64),
            None => (0.0, 0.0),
        };
        let dt_us = now_us.saturating_sub(self.last_time_us);
        if dt_us > VELOCITY_RESET_IDLE_US || prev_pt.is_none() {
            self.vx_px_s = 0.0;
            self.vy_px_s = 0.0;
        } else if dt_us > 0 {
            let dt_s = (dt_us as f64 / 1_000_000.0).max(0.0005);
            let inst_vx = dx / dt_s;
            let inst_vy = dy / dt_s;
            const ALPHA: f64 = 0.45;
            self.vx_px_s = self.vx_px_s * (1.0 - ALPHA) + inst_vx * ALPHA;
            self.vy_px_s = self.vy_px_s * (1.0 - ALPHA) + inst_vy * ALPHA;
        }

        // 3. Respect drag guard and UIPI backoff.
        if (!bridge_while_dragging && drag_active) || now_us < self.uipi_backoff_until_us {
            self.sync_cursor(pt_x, pt_y, now_us, curr_display, false);
            return HookDecision::PassThrough;
        }

        // 4. Trigger A: Segment-crossing detection (prev_pt -> curr_pt crossed src boundary).
        if let (Some((px, py)), Some(src_idx)) = (prev_pt, prev_display) {
            if curr_display != Some(src_idx) {
                if let Some(src) = topology.displays.get(src_idx) {
                    let rect = src.live_pixel_rect();
                    if let Some((exit_edge, hit_x, hit_y)) =
                        intersect_segment_exit_edge(rect, px, py, pt_x, pt_y)
                    {
                        if self.in_bounce_cooldown(now_us, src_idx, exit_edge) {
                            self.sync_cursor(pt_x, pt_y, now_us, curr_display, false);
                            return HookDecision::PassThrough;
                        }

                        let raw_px = Vec2::new(hit_x, hit_y);
                        let proj_px = Vec2::new(pt_x as f64, pt_y as f64);
                        if !is_in_corner_deadzone(
                            rect,
                            exit_edge,
                            raw_px,
                            proj_px,
                            params.corner_deadzone_px,
                        ) && !confined
                        {
                            let (exit_u, exit_v) = src.surface.pixel_to_uv(hit_x, hit_y);
                            let exit_dir = normalize_exit_dir(exit_edge, dx, dy, self.vx_px_s, self.vy_px_s);
                            if let Some(res) = topology.resolve_transition(
                                src_idx,
                                exit_u.clamp(0.0, 1.0),
                                exit_v.clamp(0.0, 1.0),
                                exit_dir,
                                params,
                            ) {
                                let target_x = res.target_px_x;
                                let target_y = res.target_px_y;
                                self.last_warp_us = now_us;
                                self.last_warp_display = Some(res.target_display_idx);
                                self.last_warp_entry_edge = Some(res.entry_edge);
                                self.pending_warp =
                                    Some((target_x, target_y, now_us.saturating_add(PENDING_WARP_TTL_US)));
                                self.sync_cursor(
                                    target_x,
                                    target_y,
                                    now_us,
                                    Some(res.target_display_idx),
                                    true,
                                );
                                return HookDecision::Warp {
                                    x: target_x,
                                    y: target_y,
                                    is_clamp: false,
                                };
                            }

                            // Bezel-wall clamp on unmatched Windows-adjacent OS seams.
                            if curr_display.is_some() {
                                let cx = pt_x.clamp(rect.x, rect.x + rect.width - 1);
                                let cy = pt_y.clamp(rect.y, rect.y + rect.height - 1);
                                self.pending_warp =
                                    Some((cx, cy, now_us.saturating_add(PENDING_CLAMP_TTL_US)));
                                self.sync_cursor(cx, cy, now_us, Some(src_idx), false);
                                return HookDecision::Warp {
                                    x: cx,
                                    y: cy,
                                    is_clamp: true,
                                };
                            }
                        }
                    }
                }
            }
        }

        // 5. Trigger B: Pushing against a clamped outer display edge.
        if let Some(src_idx) = curr_display {
            if let Some(src) = topology.displays.get(src_idx) {
                let rect = src.live_pixel_rect();
                if let Some(edge) =
                    detect_clamped_edge_push(rect, pt_x, pt_y, dx, dy, self.vx_px_s, self.vy_px_s)
                {
                    if !self.in_bounce_cooldown(now_us, src_idx, edge) && !confined {
                        let raw_px = Vec2::new(pt_x as f64, pt_y as f64);
                        let projected_px = Vec2::new(
                            raw_px.x + self.vx_px_s * 0.025,
                            raw_px.y + self.vy_px_s * 0.025,
                        );
                        if !is_in_corner_deadzone(
                            rect,
                            edge,
                            raw_px,
                            projected_px,
                            params.corner_deadzone_px,
                        ) {
                            let (exit_u, exit_v) = src.surface.pixel_to_uv(pt_x as f64, pt_y as f64);
                            let exit_dir =
                                normalize_exit_dir(edge, dx, dy, self.vx_px_s, self.vy_px_s);
                            if let Some(res) = topology.resolve_transition(
                                src_idx,
                                exit_u.clamp(0.0, 1.0),
                                exit_v.clamp(0.0, 1.0),
                                exit_dir,
                                params,
                            ) {
                                let target_x = res.target_px_x;
                                let target_y = res.target_px_y;
                                self.last_warp_us = now_us;
                                self.last_warp_display = Some(res.target_display_idx);
                                self.last_warp_entry_edge = Some(res.entry_edge);
                                self.pending_warp =
                                    Some((target_x, target_y, now_us.saturating_add(PENDING_WARP_TTL_US)));
                                self.sync_cursor(
                                    target_x,
                                    target_y,
                                    now_us,
                                    Some(res.target_display_idx),
                                    true,
                                );
                                return HookDecision::Warp {
                                    x: target_x,
                                    y: target_y,
                                    is_clamp: false,
                                };
                            }
                        }
                    }
                }
            }
        }

        self.sync_cursor(pt_x, pt_y, now_us, curr_display, false);
        HookDecision::PassThrough
    }

    #[inline]
    fn in_bounce_cooldown(&self, now_us: u64, display_idx: usize, edge: DisplayEdge) -> bool {
        self.last_warp_display == Some(display_idx)
            && self.last_warp_entry_edge == Some(edge)
            && now_us.saturating_sub(self.last_warp_us) < BOUNCE_COOLDOWN_US
    }

    #[inline]
    fn sync_cursor(
        &mut self,
        pt_x: i32,
        pt_y: i32,
        now_us: u64,
        display_idx: Option<usize>,
        reset_vel: bool,
    ) {
        self.last_pt = Some((pt_x, pt_y));
        self.last_time_us = now_us;
        self.last_display_idx = display_idx;
        if reset_vel {
            self.vx_px_s = 0.0;
            self.vy_px_s = 0.0;
        }
    }
}

#[inline]
fn find_display_containing(topology: &PreparedTopology, x: i32, y: i32) -> Option<usize> {
    for (i, d) in topology.displays.iter().enumerate() {
        let r = d.live_pixel_rect();
        if x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height {
            return Some(i);
        }
    }
    None
}

#[inline]
fn intersect_segment_exit_edge(
    rect: PixelRect,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) -> Option<(DisplayEdge, f64, f64)> {
    let dx = (x1 - x0) as f64;
    let dy = (y1 - y0) as f64;
    let min_x = rect.x as f64;
    let max_x = (rect.x + rect.width - 1) as f64;
    let min_y = rect.y as f64;
    let max_y = (rect.y + rect.height - 1) as f64;

    let mut best_t = f64::MAX;
    let mut best_edge = None;
    let mut best_pt = (x0 as f64, y0 as f64);

    if dx < -1e-6 && (x1 as f64) < min_x {
        let t = ((min_x - x0 as f64) / dx).clamp(0.0, 1.0);
        if t < best_t {
            best_t = t;
            best_edge = Some(DisplayEdge::Left);
            best_pt = (min_x, (y0 as f64 + dy * t).clamp(min_y, max_y));
        }
    }
    if dx > 1e-6 && (x1 as f64) > max_x {
        let t = ((max_x - x0 as f64) / dx).clamp(0.0, 1.0);
        if t < best_t {
            best_t = t;
            best_edge = Some(DisplayEdge::Right);
            best_pt = (max_x, (y0 as f64 + dy * t).clamp(min_y, max_y));
        }
    }
    if dy < -1e-6 && (y1 as f64) < min_y {
        let t = ((min_y - y0 as f64) / dy).clamp(0.0, 1.0);
        if t < best_t {
            best_t = t;
            best_edge = Some(DisplayEdge::Top);
            best_pt = ((x0 as f64 + dx * t).clamp(min_x, max_x), min_y);
        }
    }
    if dy > 1e-6 && (y1 as f64) > max_y {
        let t = ((max_y - y0 as f64) / dy).clamp(0.0, 1.0);
        if t < best_t {
            best_edge = Some(DisplayEdge::Bottom);
            best_pt = ((x0 as f64 + dx * t).clamp(min_x, max_x), max_y);
        }
    }

    best_edge.map(|e| (e, best_pt.0, best_pt.1))
}

#[inline]
fn detect_clamped_edge_push(
    rect: PixelRect,
    pt_x: i32,
    pt_y: i32,
    dx: f64,
    dy: f64,
    vx: f64,
    vy: f64,
) -> Option<DisplayEdge> {
    let left_dist = pt_x - rect.x;
    let right_dist = (rect.x + rect.width - 1) - pt_x;
    let top_dist = pt_y - rect.y;
    let bottom_dist = (rect.y + rect.height - 1) - pt_y;

    if left_dist <= EDGE_HIT_MARGIN_PX && (dx < 0.0 || vx <= -MIN_EDGE_PUSH_VEL_PX_PER_SEC) {
        return Some(DisplayEdge::Left);
    }
    if right_dist <= EDGE_HIT_MARGIN_PX && (dx > 0.0 || vx >= MIN_EDGE_PUSH_VEL_PX_PER_SEC) {
        return Some(DisplayEdge::Right);
    }
    if top_dist <= EDGE_HIT_MARGIN_PX && (dy < 0.0 || vy <= -MIN_EDGE_PUSH_VEL_PX_PER_SEC) {
        return Some(DisplayEdge::Top);
    }
    if bottom_dist <= EDGE_HIT_MARGIN_PX && (dy > 0.0 || vy >= MIN_EDGE_PUSH_VEL_PX_PER_SEC) {
        return Some(DisplayEdge::Bottom);
    }
    None
}

#[inline]
fn normalize_exit_dir(edge: DisplayEdge, dx: f64, dy: f64, vx: f64, vy: f64) -> Vec2 {
    let raw = if dx * dx + dy * dy >= 1.0 {
        Vec2::new(dx, dy).normalize()
    } else if vx * vx + vy * vy >= 100.0 {
        Vec2::new(vx, vy).normalize()
    } else {
        edge.outward_dir_uv()
    };
    let out = edge.outward_dir_uv();
    if raw.dot(out) < 0.15 {
        out
    } else {
        raw
    }
}

// ---------------------------------------------------------------------------
// Dedicated WH_MOUSE_LL Worker Thread (zero-lock thread-local state)
// ---------------------------------------------------------------------------

struct HookThreadContext {
    shared: Arc<SharedBridgeState>,
    processor: HookProcessor,
    epoch: Instant,
}

thread_local! {
    static HOOK_CTX: RefCell<Option<HookThreadContext>> = const { RefCell::new(None) };
}

unsafe extern "system" fn ll_mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && wparam.0 as u32 == WM_MOUSEMOVE {
        let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        let decision = HOOK_CTX.with(|cell| {
            let Ok(mut borrow) = cell.try_borrow_mut() else {
                return HookDecision::PassThrough;
            };
            let Some(ctx) = borrow.as_mut() else {
                return HookDecision::PassThrough;
            };
            if !ctx.shared.config.active_enabled.load(Ordering::Relaxed) {
                return HookDecision::PassThrough;
            }
            // Never block on the hook thread: pass through if topology writer holds lock.
            let Ok(topo_guard) = ctx.shared.topology.try_read() else {
                return HookDecision::PassThrough;
            };
            let Some(topo) = topo_guard.as_ref() else {
                return HookDecision::PassThrough;
            };
            let (params, bridge_while_dragging) = ctx.shared.config.load_params();
            let drag_active = is_window_drag_active();
            let now_us = ctx.epoch.elapsed().as_micros() as u64;
            let confined = false; // Checked live right before calling SetCursorPos.
            ctx.processor.process_move(
                info.pt.x,
                info.pt.y,
                info.flags,
                info.dwExtraInfo,
                now_us,
                topo,
                &params,
                bridge_while_dragging,
                drag_active,
                confined,
            )
        });

        if let HookDecision::Warp { x, y, is_clamp } = decision {
            if is_cursor_confined_live() {
                return CallNextHookEx(None, code, wparam, lparam);
            }
            if SetCursorPos(x, y).is_err() {
                HOOK_CTX.with(|cell| {
                    if let Ok(mut borrow) = cell.try_borrow_mut() {
                        if let Some(ctx) = borrow.as_mut() {
                            let now_us = ctx.epoch.elapsed().as_micros() as u64;
                            ctx.processor.note_uipi_failure(now_us);
                        }
                    }
                });
                return CallNextHookEx(None, code, wparam, lparam);
            }
            // Mixed-DPI safeguard: retry once if Windows shifted the landed coordinate.
            if !is_clamp {
                let mut landed = POINT::default();
                if GetCursorPos(&mut landed).is_ok()
                    && ((landed.x - x).abs() > SELF_WARP_TOL_PX
                        || (landed.y - y).abs() > SELF_WARP_TOL_PX)
                {
                    let _ = SetCursorPos(x, y);
                }
            }
            return LRESULT(1);
        }
    }

    CallNextHookEx(None, code, wparam, lparam)
}

pub struct MouseHookWorker {
    thread_id: Arc<AtomicU32>,
    join: Option<JoinHandle<()>>,
}

impl MouseHookWorker {
    pub fn start(shared: Arc<SharedBridgeState>) -> Option<Self> {
        let (ready_tx, ready_rx) = mpsc::channel::<bool>();
        let thread_id = Arc::new(AtomicU32::new(0));
        let tid_worker = Arc::clone(&thread_id);

        let join = thread::spawn(move || unsafe {
            let tid = GetCurrentThreadId();
            tid_worker.store(tid, Ordering::SeqCst);

            HOOK_CTX.with(|cell| {
                *cell.borrow_mut() = Some(HookThreadContext {
                    shared,
                    processor: HookProcessor::new(),
                    epoch: Instant::now(),
                });
            });

            let hook: HHOOK = match SetWindowsHookExW(WH_MOUSE_LL, Some(ll_mouse_proc), None, 0) {
                Ok(h) => h,
                Err(_) => {
                    HOOK_CTX.with(|cell| *cell.borrow_mut() = None);
                    let _ = ready_tx.send(false);
                    return;
                }
            };
            let _ = ready_tx.send(true);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let _ = UnhookWindowsHookEx(hook);
            HOOK_CTX.with(|cell| *cell.borrow_mut() = None);
        });

        match ready_rx.recv() {
            Ok(true) => Some(Self {
                thread_id,
                join: Some(join),
            }),
            _ => {
                let _ = join.join();
                None
            }
        }
    }

    pub fn stop(&mut self) {
        let tid = self.thread_id.load(Ordering::SeqCst);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        self.thread_id.store(0, Ordering::SeqCst);
    }
}

impl Drop for MouseHookWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desk::matcher::{LiveDisplay, MatchTier, MatchedDisplay};
    use crate::desk::schema::{
        BezelsMm, DesktopSpec, DisplayNode, DisplayPose, HardwareSpec, PhysicalSpec, PixelSize,
        Vec3, ViewerStage,
    };
    use windows::Win32::UI::WindowsAndMessaging::LLMHF_INJECTED;

    fn make_matched(
        id: &str,
        rect: PixelRect,
        w_mm: f64,
        h_mm: f64,
        center: Vec3,
        quat: [f64; 4],
    ) -> MatchedDisplay {
        MatchedDisplay {
            node: DisplayNode {
                id: id.into(),
                display_name: id.into(),
                color_tag_hex: "#FFF".into(),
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
    }

    fn real_topo() -> PreparedTopology {
        let viewer = ViewerStage {
            eye_position_mm: Vec3::new(-28.649, 48.321, 646.327),
            orientation_quat: [-0.0695, -0.0464, 0.0019, 0.9965],
            head_radius_mm: 90.0,
            fov_horizontal_deg: 78.038,
            source: "photo_calibrated".into(),
        };
        let ne160 = make_matched(
            "ne160",
            PixelRect { x: 0, y: 0, width: 2560, height: 1600 },
            344.0, 215.0,
            Vec3::new(0.0, 0.0, 0.0), [0.0, 0.0, 0.0, 1.0],
        );
        let arzopa = make_matched(
            "arzopa",
            PixelRect { x: -2560, y: 0, width: 2560, height: 1600 },
            344.0, 215.0,
            Vec3::new(-351.2757, -4.9285, 51.2331),
            [-0.0121, 0.1413, 0.0137, 0.9898],
        );
        let tabs8 = make_matched(
            "tabs8",
            PixelRect { x: -2560, y: 1600, width: 2560, height: 1600 },
            243.4, 137.1,
            Vec3::new(-317.6662, -147.6426, 118.5763),
            [-0.5776, 0.1079, 0.0923, 0.8039],
        );
        PreparedTopology::from_matched(&viewer, &[ne160, arzopa, tabs8])
    }

    #[test]
    fn fast_swipe_across_arzopa_tabs8_remaps_and_suppresses_bounce_and_self_warp() {
        let topo = real_topo();
        let params = TransitionParams::default();
        let mut proc = HookProcessor::new();

        // Prime inside ARZOPA bottom-center
        assert_eq!(
            proc.process_move(-1280, 1580, 0, 0, 10_000, &topo, &params, false, false, false),
            HookDecision::PassThrough
        );
        // Fast swipe straight across y=1600 into Tab S8 OS pixels
        let dec = proc.process_move(-1280, 1620, 0, 0, 18_000, &topo, &params, false, false, false);
        let HookDecision::Warp { x, y, is_clamp } = dec else {
            panic!("expected warp remap, got {dec:?}");
        };
        assert!(!is_clamp);
        assert!(y >= 1600 && y <= 1605, "expected landing at Tab S8 top edge, got y={y}");
        assert!(x != -1280, "expected physical hinge remap away from raw OS x=-1280, got x={x}");

        // Self-warp notification (WITHOUT LLMHF_INJECTED!) must be suppressed
        assert_eq!(
            proc.process_move(x, y, 0, 0, 20_000, &topo, &params, false, false, false),
            HookDecision::PassThrough
        );

        // Immediate bounce-back within 40 ms cooldown must NOT jump back to ARZOPA
        assert_eq!(
            proc.process_move(x, 1590, 0, 0, 30_000, &topo, &params, false, false, false),
            HookDecision::PassThrough
        );
    }

    #[test]
    fn overhang_crossing_clamps_like_physical_bezel_wall() {
        let topo = real_topo();
        let params = TransitionParams {
            raycast_fallback: false,
            ..Default::default()
        };
        let mut proc = HookProcessor::new();
        // Far left of ARZOPA (outside Tab S8's 243.4 mm physical width)
        proc.process_move(-2420, 1585, 0, 0, 10_000, &topo, &params, false, false, false);
        let dec = proc.process_move(-2420, 1620, 0, 0, 18_000, &topo, &params, false, false, false);
        assert_eq!(
            dec,
            HookDecision::Warp {
                x: -2420,
                y: 1599,
                is_clamp: true
            }
        );
    }

    #[test]
    fn respects_drag_confinement_touch_injected_corner_and_uipi_backoff() {
        let topo = real_topo();
        let params = TransitionParams::default();

        // Drag active with bridge_while_dragging = false
        let mut p = HookProcessor::new();
        p.process_move(-1280, 1580, 0, 0, 10_000, &topo, &params, false, true, false);
        assert_eq!(
            p.process_move(-1280, 1620, 0, 0, 18_000, &topo, &params, false, true, false),
            HookDecision::PassThrough
        );

        // Confined pointer (ClipCursor)
        let mut p2 = HookProcessor::new();
        p2.process_move(-1280, 1580, 0, 0, 10_000, &topo, &params, false, false, true);
        assert_eq!(
            p2.process_move(-1280, 1620, 0, 0, 18_000, &topo, &params, false, false, true),
            HookDecision::PassThrough
        );

        // Injected and touch/pen promoted
        let mut p3 = HookProcessor::new();
        p3.process_move(-1280, 1580, 0, 0, 10_000, &topo, &params, false, false, false);
        assert_eq!(
            p3.process_move(-1280, 1620, LLMHF_INJECTED, 0, 18_000, &topo, &params, false, false, false),
            HookDecision::PassThrough
        );
        assert_eq!(
            p3.process_move(-1280, 1620, 0, 0xFF51_5701, 18_000, &topo, &params, false, false, false),
            HookDecision::PassThrough
        );

        // Corner deadzone blocks close-button corner flicks
        let mut p4 = HookProcessor::new();
        p4.process_move(50, 10, 0, 0, 10_000, &topo, &params, false, false, false);
        assert_eq!(
            p4.process_move(-10, 10, 0, 0, 18_000, &topo, &params, false, false, false),
            HookDecision::PassThrough
        );

        // UIPI backoff suppresses hot retries for 250 ms
        let mut p5 = HookProcessor::new();
        p5.note_uipi_failure(10_000);
        p5.process_move(-1280, 1580, 0, 0, 20_000, &topo, &params, false, false, false);
        assert_eq!(
            p5.process_move(-1280, 1620, 0, 0, 30_000, &topo, &params, false, false, false),
            HookDecision::PassThrough
        );
    }

    #[test]
    fn clamped_outer_edge_push_raycasts_tabs8_to_ne160() {
        let topo = real_topo();
        let params = TransitionParams::default();
        let mut p = HookProcessor::new();
        p.process_move(-20, 1750, 0, 0, 10_000, &topo, &params, false, false, false);
        let dec = p.process_move(-1, 1748, 0, 0, 18_000, &topo, &params, false, false, false);
        if let HookDecision::Warp { x, is_clamp, .. } = dec {
            assert!(!is_clamp);
            assert!(x >= 0, "expected warp onto NE160 (x >= 0), got x={x}");
        } else {
            panic!("expected raycast warp from Tab S8 upper-right to NE160, got {dec:?}");
        }
    }

    #[test]
    fn thousand_hz_throughput_sanity_check() {
        let topo = real_topo();
        let params = TransitionParams::default();
        let mut p = HookProcessor::new();
        let start = Instant::now();
        for i in 0..10_000i32 {
            let x = 200 + (i % 1800);
            let y = 300 + (i % 900);
            let _ = p.process_move(x, y, 0, 0, (i as u64) * 1000, &topo, &params, false, false, false);
        }
        let avg_us = start.elapsed().as_secs_f64() * 1_000_000.0 / 10_000.0;
        assert!(avg_us < 10.0, "hook processor too slow for 1000Hz: {avg_us:.2} us/event");
    }
}
