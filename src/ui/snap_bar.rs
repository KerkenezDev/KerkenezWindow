use crate::core::geometry::{default_floating_bounds, scale_for_dpi, RectI, TOP_BAR_HEIGHT_96};
use crate::core::layout::{templates_for_aspect, AspectClass, LayoutTemplate, RectF};
use crate::sys::theme::{apply_dwm_backdrop, apply_dwm_corners, apply_dwm_dark_mode, ThemeColors};
use crate::ui::d2d::{d2d_rect, d2d_rrect, draw_text_str, make_brush, DCompContext, DCompSurface};
use std::cell::RefCell;
use std::rc::Rc;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Direct2D::ID2D1StrokeStyle;
use windows::Win32::Graphics::DirectWrite::IDWriteTextFormat;
use windows::Win32::Graphics::Dwm::{DWMSBT_TRANSIENTWINDOW, DWMWCP_ROUND};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, HBRUSH, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForMonitor;
use windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, KillTimer, RegisterClassExW, SetTimer,
    SetWindowPos, ShowWindow, CS_HREDRAW, CS_VREDRAW, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const ANIM_TIMER_ID: usize = 9101;
const GHOST_TIMER_ID: usize = 9102;
const PILL_TIMER_ID: usize = 9103;

pub fn is_snap_bar_timer(tid: usize) -> bool {
    matches!(tid, ANIM_TIMER_ID | GHOST_TIMER_ID | PILL_TIMER_ID)
}

const BAR_CLASS: &str = "Kerkenez_SnapBar";
const PILL_CLASS: &str = "Kerkenez_SnapPeekPill";
const GHOST_CLASS: &str = "Kerkenez_GhostOverlay";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapBarMode {
    Hidden,
    PeekPill,
    ExpandedBar,
}

#[derive(Debug, Clone)]
pub struct SnapDropSelection {
    pub template: LayoutTemplate,
    pub zone_id: usize,
    pub work_area: RectI,
    pub monitor_dpi: u32,
}

#[derive(Debug, Clone, Copy)]
struct CardHitRect {
    tmpl_idx: usize,
    zone_id: usize,
    rect_px: RectI,
}

pub struct SnapBarController {
    _ctx: Rc<DCompContext>,
    bar_hwnd: HWND,
    bar_surface: DCompSurface,
    pill_hwnd: HWND,
    pill_surface: DCompSurface,
    ghost_hwnd: HWND,
    ghost_surface: DCompSurface,
    text_fmt: IDWriteTextFormat,
    dashed_stroke: ID2D1StrokeStyle,

    theme: ThemeColors,
    mode: SnapBarMode,
    visible: bool,
    elevated_warning: bool,
    anim_progress: f32, // 0.0 hidden -> 1.0 settled
    target_visible: bool,

    pill_visible: bool,
    pill_anim: f32,
    pill_x: i32,
    pill_y_shown: i32,
    pill_w: i32,
    pill_h: i32,

    monitor_rect: RectI,
    work_area: RectI,
    monitor_dpi: u32,
    templates: Vec<LayoutTemplate>,
    hit_rects: Vec<CardHitRect>,
    hovered_card: Option<usize>,
    hovered_zone: Option<(usize, usize)>, // (tmpl_idx, zone_id)

    bar_x: i32,
    bar_y_shown: i32,
    bar_w: i32,
    bar_h: i32,

    // Smooth ghost preview bounds in monitor-local DIPs
    ghost_visible: bool,
    ghost_current: Option<RectF>,
    ghost_target: Option<RectF>,
    ghost_group_bounds: Option<RectF>,
}

thread_local! {
    static CLASSES_REGISTERED: RefCell<bool> = const { RefCell::new(false) };
}

fn ensure_classes() {
    CLASSES_REGISTERED.with(|reg| {
        if *reg.borrow() {
            return;
        }
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let bar_w: Vec<u16> = BAR_CLASS.encode_utf16().chain(Some(0)).collect();
            let pill_w: Vec<u16> = PILL_CLASS.encode_utf16().chain(Some(0)).collect();
            let ghost_w: Vec<u16> = GHOST_CLASS.encode_utf16().chain(Some(0)).collect();

            for cls_ptr in [bar_w.as_ptr(), pill_w.as_ptr(), ghost_w.as_ptr()] {
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    style: CS_HREDRAW | CS_VREDRAW,
                    lpfnWndProc: Some(def_proc),
                    hInstance: hinst,
                    hbrBackground: HBRUSH::default(),
                    lpszClassName: PCWSTR(cls_ptr),
                    ..Default::default()
                };
                let _ = RegisterClassExW(&wc);
            }
        }
        *reg.borrow_mut() = true;
    });
}

unsafe extern "system" fn def_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

impl SnapBarController {
    pub fn new(ctx: Rc<DCompContext>, theme: ThemeColors) -> windows::core::Result<Self> {
        ensure_classes();
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let bar_cls: Vec<u16> = BAR_CLASS.encode_utf16().chain(Some(0)).collect();
            let pill_cls: Vec<u16> = PILL_CLASS.encode_utf16().chain(Some(0)).collect();
            let ghost_cls: Vec<u16> = GHOST_CLASS.encode_utf16().chain(Some(0)).collect();
            let empty: Vec<u16> = vec![0];

            let bar_hwnd = CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_NOREDIRECTIONBITMAP
                    | WS_EX_TRANSPARENT,
                PCWSTR(bar_cls.as_ptr()),
                PCWSTR(empty.as_ptr()),
                WS_POPUP,
                0,
                0,
                640,
                96,
                None,
                None,
                Some(hinst),
                None,
            )?;

            let pill_hwnd = CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_NOREDIRECTIONBITMAP
                    | WS_EX_TRANSPARENT,
                PCWSTR(pill_cls.as_ptr()),
                PCWSTR(empty.as_ptr()),
                WS_POPUP,
                0,
                0,
                180,
                14,
                None,
                None,
                Some(hinst),
                None,
            )?;

            let ghost_hwnd = CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_NOREDIRECTIONBITMAP
                    | WS_EX_TRANSPARENT,
                PCWSTR(ghost_cls.as_ptr()),
                PCWSTR(empty.as_ptr()),
                WS_POPUP,
                0,
                0,
                800,
                600,
                None,
                None,
                Some(hinst),
                None,
            )?;

            apply_dwm_dark_mode(bar_hwnd, theme.dark_mode);
            apply_dwm_backdrop(bar_hwnd, DWMSBT_TRANSIENTWINDOW);
            apply_dwm_corners(bar_hwnd, DWMWCP_ROUND);

            apply_dwm_dark_mode(pill_hwnd, theme.dark_mode);
            apply_dwm_backdrop(pill_hwnd, DWMSBT_TRANSIENTWINDOW);
            apply_dwm_corners(pill_hwnd, DWMWCP_ROUND);

            apply_dwm_dark_mode(ghost_hwnd, theme.dark_mode);
            apply_dwm_corners(ghost_hwnd, DWMWCP_ROUND);

            let bar_surface = DCompSurface::new(ctx.clone(), bar_hwnd, 640, 96)?;
            let pill_surface = DCompSurface::new(ctx.clone(), pill_hwnd, 180, 14)?;
            let ghost_surface = DCompSurface::new(ctx.clone(), ghost_hwnd, 800, 600)?;
            let text_fmt = ctx.create_text_format("Segoe UI Variable Text", 12.5, true, true)?;
            let dashed_stroke = ctx.create_dashed_stroke()?;

            Ok(Self {
                _ctx: ctx,
                bar_hwnd,
                bar_surface,
                pill_hwnd,
                pill_surface,
                ghost_hwnd,
                ghost_surface,
                text_fmt,
                dashed_stroke,
                theme,
                mode: SnapBarMode::Hidden,
                visible: false,
                elevated_warning: false,
                anim_progress: 0.0,
                target_visible: false,
                pill_visible: false,
                pill_anim: 0.0,
                pill_x: 0,
                pill_y_shown: 0,
                pill_w: 180,
                pill_h: 14,
                monitor_rect: RectI::new(0, 0, 1920, 1080),
                work_area: RectI::new(0, 0, 1920, 1032),
                monitor_dpi: 96,
                templates: templates_for_aspect(AspectClass::Standard),
                hit_rects: Vec::new(),
                hovered_card: None,
                hovered_zone: None,
                bar_x: 0,
                bar_y_shown: 0,
                bar_w: 640,
                bar_h: 96,
                ghost_visible: false,
                ghost_current: None,
                ghost_target: None,
                ghost_group_bounds: None,
            })
        }
    }

    pub fn bar_hwnd(&self) -> HWND {
        self.bar_hwnd
    }

    pub fn pill_hwnd(&self) -> HWND {
        self.pill_hwnd
    }

    pub fn ghost_hwnd(&self) -> HWND {
        self.ghost_hwnd
    }

    pub fn set_theme(&mut self, theme: ThemeColors) {
        self.theme = theme;
        apply_dwm_dark_mode(self.bar_hwnd, theme.dark_mode);
        apply_dwm_dark_mode(self.pill_hwnd, theme.dark_mode);
        apply_dwm_dark_mode(self.ghost_hwnd, theme.dark_mode);
        if self.visible {
            self.render_bar();
        }
        if self.pill_visible {
            self.render_pill();
        }
        if self.ghost_visible {
            self.render_ghost();
        }
    }

    /// Updates Snap Bar discovery pill & expanded layout selector during an active window drag.
    pub fn on_drag_tick(
        &mut self,
        cursor: POINT,
        edge_trigger_px: i32,
        accessible: bool,
        timer_host: HWND,
    ) {
        let (mon_rect, work_area, dpi) = monitor_info_at_point(cursor);
        let pill_rect = compute_peek_pill_bounds(work_area, dpi);
        let in_bottom_hotzone = cursor.y >= mon_rect.bottom - edge_trigger_px.max(6)
            && cursor.y <= mon_rect.bottom + 2
            && cursor.x >= mon_rect.left
            && cursor.x <= mon_rect.right;
        let in_pill_hotzone = is_pill_hover_hit(cursor.x, cursor.y, pill_rect, work_area, dpi);
        let should_expand = in_bottom_hotzone || in_pill_hotzone;

        let dismiss_y = self.bar_y_shown - scale_for_dpi(36, dpi);
        let inside_bar_zone = self.visible
            && cursor.x >= self.bar_x - scale_for_dpi(40, dpi)
            && cursor.x <= self.bar_x + self.bar_w + scale_for_dpi(40, dpi)
            && cursor.y >= dismiss_y;

        match self.mode {
            SnapBarMode::Hidden => {
                if should_expand {
                    self.mode = SnapBarMode::ExpandedBar;
                    self.show_for_monitor(mon_rect, work_area, dpi, !accessible, timer_host);
                } else {
                    self.mode = SnapBarMode::PeekPill;
                    self.show_pill_for_monitor(mon_rect, work_area, dpi, timer_host);
                }
            }
            SnapBarMode::PeekPill => {
                if should_expand {
                    self.hide_pill(timer_host);
                    self.mode = SnapBarMode::ExpandedBar;
                    self.show_for_monitor(mon_rect, work_area, dpi, !accessible, timer_host);
                } else if mon_rect != self.monitor_rect {
                    self.show_pill_for_monitor(mon_rect, work_area, dpi, timer_host);
                }
            }
            SnapBarMode::ExpandedBar => {
                if mon_rect != self.monitor_rect && should_expand {
                    self.show_for_monitor(mon_rect, work_area, dpi, !accessible, timer_host);
                } else if !should_expand && !inside_bar_zone {
                    // Collapse back into the bottom peek pill while drag continues
                    self.hide_bar_only(timer_host);
                    self.mode = SnapBarMode::PeekPill;
                    self.show_pill_for_monitor(mon_rect, work_area, dpi, timer_host);
                    return;
                }
            }
        }

        if self.mode == SnapBarMode::ExpandedBar && self.visible && !self.elevated_warning {
            self.update_hover(cursor, timer_host);
        }
    }

    pub fn kill_timers(&self, timer_host: HWND) {
        unsafe {
            let _ = KillTimer(Some(timer_host), ANIM_TIMER_ID);
            let _ = KillTimer(Some(timer_host), GHOST_TIMER_ID);
            let _ = KillTimer(Some(timer_host), PILL_TIMER_ID);
        }
    }

    pub fn take_selection_and_cleanup(&mut self, timer_host: HWND) -> Option<SnapDropSelection> {
        let result = if self.mode == SnapBarMode::ExpandedBar && self.visible && !self.elevated_warning {
            self.hovered_zone.map(|(tmpl_idx, zone_id)| SnapDropSelection {
                template: self.templates[tmpl_idx].clone(),
                zone_id,
                work_area: self.work_area,
                monitor_dpi: self.monitor_dpi,
            })
        } else {
            None
        };
        self.mode = SnapBarMode::Hidden;
        self.visible = false;
        self.target_visible = false;
        self.pill_visible = false;
        self.ghost_visible = false;
        self.hovered_card = None;
        self.hovered_zone = None;
        self.kill_timers(timer_host);
        unsafe {
            let _ = ShowWindow(self.bar_hwnd, SW_HIDE);
            let _ = ShowWindow(self.pill_hwnd, SW_HIDE);
            let _ = ShowWindow(self.ghost_hwnd, SW_HIDE);
        }
        result
    }

    pub fn self_test_render(&mut self) -> windows::core::Result<()> {
        let clear = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        self.pill_surface.draw(96.0, clear, |_, _, _| {})?;
        self.bar_surface.draw(96.0, clear, |_, _, _| {})?;
        self.ghost_surface.draw(96.0, clear, |_, _, _| {})?;
        Ok(())
    }

    pub fn on_timer(&mut self, timer_id: usize, timer_host: HWND) {
        if timer_id == ANIM_TIMER_ID {
            let step = 0.16;
            if self.target_visible {
                self.anim_progress = (self.anim_progress + step).min(1.0);
                self.apply_bar_anim_pos();
                self.render_bar();
                if self.anim_progress >= 1.0 {
                    unsafe {
                        let _ = KillTimer(Some(timer_host), ANIM_TIMER_ID);
                    }
                }
            } else {
                self.anim_progress = (self.anim_progress - step * 1.3).max(0.0);
                self.apply_bar_anim_pos();
                if self.anim_progress <= 0.0 {
                    self.visible = false;
                    unsafe {
                        let _ = ShowWindow(self.bar_hwnd, SW_HIDE);
                        let _ = KillTimer(Some(timer_host), ANIM_TIMER_ID);
                    }
                } else {
                    self.render_bar();
                }
            }
        } else if timer_id == PILL_TIMER_ID {
            if !self.pill_visible {
                unsafe {
                    let _ = KillTimer(Some(timer_host), PILL_TIMER_ID);
                }
                return;
            }
            self.pill_anim = (self.pill_anim + 0.18).min(1.0);
            self.apply_pill_anim_pos();
            self.render_pill();
            if self.pill_anim >= 1.0 {
                unsafe {
                    let _ = KillTimer(Some(timer_host), PILL_TIMER_ID);
                }
            }
        } else if timer_id == GHOST_TIMER_ID {
            if !self.ghost_visible {
                unsafe {
                    let _ = KillTimer(Some(timer_host), GHOST_TIMER_ID);
                }
                return;
            }
            if let (Some(curr), Some(tgt)) = (self.ghost_current, self.ghost_target) {
                let lerp = |a: f32, b: f32| a + (b - a) * 0.30;
                let next = RectF::new(
                    lerp(curr.left, tgt.left),
                    lerp(curr.top, tgt.top),
                    lerp(curr.right, tgt.right),
                    lerp(curr.bottom, tgt.bottom),
                );
                let done = (next.left - tgt.left).abs() < 0.75
                    && (next.top - tgt.top).abs() < 0.75
                    && (next.right - tgt.right).abs() < 0.75
                    && (next.bottom - tgt.bottom).abs() < 0.75;
                self.ghost_current = Some(if done { tgt } else { next });
                self.render_ghost();
                if done {
                    unsafe {
                        let _ = KillTimer(Some(timer_host), GHOST_TIMER_ID);
                    }
                }
            }
        }
    }

    fn show_for_monitor(
        &mut self,
        mon_rect: RectI,
        work_area: RectI,
        dpi: u32,
        elevated_warning: bool,
        timer_host: HWND,
    ) {
        self.monitor_rect = mon_rect;
        self.work_area = work_area;
        self.monitor_dpi = dpi;
        self.elevated_warning = elevated_warning;
        self.hovered_card = None;
        self.hovered_zone = None;

        let aspect = AspectClass::from_dimensions(work_area.width(), work_area.height());
        self.templates = templates_for_aspect(aspect);

        // Compute Win11 1:1 Snap Bar dimensions
        let count = self.templates.len() as i32;
        let card_w = scale_for_dpi(88, dpi);
        let card_h = scale_for_dpi(56, dpi);
        let card_gap = scale_for_dpi(12, dpi);
        let pad_x = scale_for_dpi(14, dpi);
        let pad_y = scale_for_dpi(12, dpi);

        if elevated_warning {
            self.bar_w = scale_for_dpi(320, dpi);
            self.bar_h = scale_for_dpi(48, dpi);
        } else {
            self.bar_w = pad_x * 2 + count * card_w + (count - 1).max(0) * card_gap;
            self.bar_h = pad_y * 2 + card_h;
        }
        self.bar_x = work_area.left + (work_area.width() - self.bar_w) / 2;
        self.bar_y_shown = work_area.bottom - self.bar_h - scale_for_dpi(10, dpi);

        // Rebuild zone hit rectangles in screen coordinates
        self.hit_rects.clear();
        if !elevated_warning {
            for (idx, tmpl) in self.templates.iter().enumerate() {
                let cx = self.bar_x + pad_x + (idx as i32) * (card_w + card_gap);
                let cy = self.bar_y_shown + pad_y;
                let inner_pad = scale_for_dpi(5, dpi);
                let inner_rect = RectF::new(
                    (cx + inner_pad) as f32,
                    (cy + inner_pad) as f32,
                    (cx + card_w - inner_pad) as f32,
                    (cy + card_h - inner_pad) as f32,
                );
                for z in tmpl.root.compute_zones(inner_rect) {
                    self.hit_rects.push(CardHitRect {
                        tmpl_idx: idx,
                        zone_id: z.zone_id,
                        rect_px: RectI::from_rectf(z.rect),
                    });
                }
            }
        }

        self.visible = true;
        self.target_visible = true;
        if self.anim_progress < 0.05 {
            self.anim_progress = 0.05;
        }

        let _ = self.bar_surface.resize(self.bar_w as u32, self.bar_h as u32);
        self.apply_bar_anim_pos();
        self.render_bar();

        unsafe {
            let _ = SetTimer(Some(timer_host), ANIM_TIMER_ID, 16, None);
        }
    }

    fn hide_bar_only(&mut self, timer_host: HWND) {
        if !self.visible && !self.ghost_visible {
            return;
        }
        self.target_visible = false;
        self.hovered_card = None;
        self.hovered_zone = None;
        self.hide_ghost(timer_host);
        unsafe {
            let _ = SetTimer(Some(timer_host), ANIM_TIMER_ID, 16, None);
        }
    }

    fn show_pill_for_monitor(
        &mut self,
        mon_rect: RectI,
        work_area: RectI,
        dpi: u32,
        timer_host: HWND,
    ) {
        self.monitor_rect = mon_rect;
        self.work_area = work_area;
        self.monitor_dpi = dpi;
        let pr = compute_peek_pill_bounds(work_area, dpi);
        self.pill_x = pr.left;
        self.pill_y_shown = pr.top;
        self.pill_w = pr.width();
        self.pill_h = pr.height();
        let _ = self
            .pill_surface
            .resize(self.pill_w as u32, self.pill_h as u32);

        if !self.pill_visible {
            self.pill_visible = true;
            self.pill_anim = 0.08;
        }
        self.apply_pill_anim_pos();
        self.render_pill();
        unsafe {
            let _ = SetTimer(Some(timer_host), PILL_TIMER_ID, 16, None);
        }
    }

    fn hide_pill(&mut self, timer_host: HWND) {
        self.pill_visible = false;
        self.pill_anim = 0.0;
        unsafe {
            let _ = KillTimer(Some(timer_host), PILL_TIMER_ID);
            let _ = ShowWindow(self.pill_hwnd, SW_HIDE);
        }
    }

    fn apply_pill_anim_pos(&self) {
        let ease = 1.0 - (1.0 - self.pill_anim).powi(3);
        let slide = scale_for_dpi(12, self.monitor_dpi) as f32;
        let y = (self.pill_y_shown as f32 + (1.0 - ease) * slide).round() as i32;
        unsafe {
            let _ = SetWindowPos(
                self.pill_hwnd,
                Some(HWND_TOPMOST),
                self.pill_x,
                y,
                self.pill_w,
                self.pill_h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    fn render_pill(&self) {
        let dpi = self.monitor_dpi as f32;
        let alpha = (0.35 + 0.65 * self.pill_anim).clamp(0.0, 1.0);
        let clear = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        let _ = self.pill_surface.draw(dpi, clear, |dc, w, h| unsafe {
            let mut bg_col = self.theme.bar_surface;
            bg_col.a *= alpha;
            if let Ok(bg_b) = make_brush(dc, bg_col) {
                dc.FillRoundedRectangle(&d2d_rrect(0.5, 0.5, w - 0.5, h - 0.5, 7.0), &bg_b);
            }
            if let Ok(border_b) = make_brush(dc, self.theme.bar_border) {
                dc.DrawRoundedRectangle(
                    &d2d_rrect(0.5, 0.5, w - 0.5, h - 0.5, 7.0),
                    &border_b,
                    1.0,
                    None,
                );
            }
            // Centered Fluent grab-handle pill indicator (1:1 Windows 11 Snap Bar peek)
            let mut pill_col = self.theme.text_secondary;
            pill_col.a = (0.72 * alpha).clamp(0.0, 0.9);
            if let Ok(pb) = make_brush(dc, pill_col) {
                let pw = 46.0f32.min(w * 0.45);
                let ph = 3.5f32;
                let px = (w - pw) * 0.5;
                let py = (h - ph) * 0.5;
                dc.FillRoundedRectangle(&d2d_rrect(px, py, px + pw, py + ph, 1.75), &pb);
            }
        });
    }

    fn apply_bar_anim_pos(&self) {
        let ease = 1.0 - (1.0 - self.anim_progress).powi(3);
        let slide_dist = scale_for_dpi(28, self.monitor_dpi) as f32;
        let y = (self.bar_y_shown as f32 + (1.0 - ease) * slide_dist).round() as i32;
        unsafe {
            let _ = SetWindowPos(
                self.bar_hwnd,
                Some(HWND_TOPMOST),
                self.bar_x,
                y,
                self.bar_w,
                self.bar_h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    fn update_hover(&mut self, cursor: POINT, timer_host: HWND) {
        let mut found = None;
        for hr in &self.hit_rects {
            // Slight forgiving hit margin on Y so approaching bottom edge locks cleanly
            let expanded = RectI::new(
                hr.rect_px.left - 2,
                hr.rect_px.top - 4,
                hr.rect_px.right + 2,
                hr.rect_px.bottom + 18,
            );
            if expanded.contains_pt(cursor.x, cursor.y) {
                found = Some((hr.tmpl_idx, hr.zone_id));
                break;
            }
        }

        if found != self.hovered_zone {
            self.hovered_zone = found;
            self.hovered_card = found.map(|(t, _)| t);
            self.render_bar();

            if let Some((tmpl_idx, zone_id)) = found {
                self.show_ghost_for_zone(tmpl_idx, zone_id, timer_host);
            } else {
                self.hide_ghost(timer_host);
            }
        }
    }

    fn show_ghost_for_zone(&mut self, tmpl_idx: usize, zone_id: usize, timer_host: HWND) {
        let floating = default_floating_bounds(self.work_area);
        let scale = (self.monitor_dpi as f32 / 96.0).max(0.5);
        let caption_px = scale_for_dpi(TOP_BAR_HEIGHT_96, self.monitor_dpi);
        let body_px = RectI::new(
            floating.left,
            floating.top + caption_px,
            floating.right,
            floating.bottom,
        );
        let zones = self.templates[tmpl_idx].root.compute_zones(body_px.to_rectf());
        let Some(zone) = zones.into_iter().find(|z| z.zone_id == zone_id) else {
            return;
        };

        // Convert to work_area-local DIPs
        let to_local_dip = |r: RectF| {
            RectF::new(
                (r.left - self.work_area.left as f32) / scale,
                (r.top - self.work_area.top as f32) / scale,
                (r.right - self.work_area.left as f32) / scale,
                (r.bottom - self.work_area.top as f32) / scale,
            )
        };

        let target_dip = to_local_dip(zone.rect);
        self.ghost_group_bounds = Some(to_local_dip(floating.to_rectf()));
        self.ghost_target = Some(target_dip);
        if self.ghost_current.is_none() {
            // Subtle start scale inward
            let cx = (target_dip.left + target_dip.right) * 0.5;
            let cy = (target_dip.top + target_dip.bottom) * 0.5;
            self.ghost_current = Some(RectF::new(
                cx - target_dip.width() * 0.42,
                cy - target_dip.height() * 0.42,
                cx + target_dip.width() * 0.42,
                cy + target_dip.height() * 0.42,
            ));
        }

        if !self.ghost_visible {
            self.ghost_visible = true;
            let _ = self
                .ghost_surface
                .resize(self.work_area.width() as u32, self.work_area.height() as u32);
            unsafe {
                let _ = SetWindowPos(
                    self.ghost_hwnd,
                    Some(HWND_TOPMOST),
                    self.work_area.left,
                    self.work_area.top,
                    self.work_area.width(),
                    self.work_area.height(),
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                // Keep Snap Bar visually above ghost overlay
                let _ = SetWindowPos(
                    self.bar_hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                );
            }
        }
        self.render_ghost();
        unsafe {
            let _ = SetTimer(Some(timer_host), GHOST_TIMER_ID, 16, None);
        }
    }

    fn hide_ghost(&mut self, timer_host: HWND) {
        self.ghost_visible = false;
        self.ghost_current = None;
        self.ghost_target = None;
        unsafe {
            let _ = KillTimer(Some(timer_host), GHOST_TIMER_ID);
            let _ = ShowWindow(self.ghost_hwnd, SW_HIDE);
        }
    }

    fn render_bar(&self) {
        let dpi = self.monitor_dpi as f32;
        let alpha = (0.35 + 0.65 * self.anim_progress).clamp(0.0, 1.0);
        let clear = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        let _ = self.bar_surface.draw(dpi, clear, |dc, w, h| unsafe {
            let mut bg_col = self.theme.bar_surface;
            bg_col.a *= alpha;
            if let Ok(bg_b) = make_brush(dc, bg_col) {
                dc.FillRoundedRectangle(&d2d_rrect(0.5, 0.5, w - 0.5, h - 0.5, 8.0), &bg_b);
            }
            if let Ok(border_b) = make_brush(dc, self.theme.bar_border) {
                dc.DrawRoundedRectangle(&d2d_rrect(0.5, 0.5, w - 0.5, h - 0.5, 8.0), &border_b, 1.0, None);
            }

            if self.elevated_warning {
                if let Ok(txt_b) = make_brush(dc, self.theme.text_primary) {
                    draw_text_str(
                        dc,
                        "Elevated window cannot be fused",
                        &self.text_fmt,
                        d2d_rect(10.0, 4.0, w - 10.0, h - 4.0),
                        &txt_b,
                    );
                }
                return;
            }

            let card_w = 88.0f32;
            let card_h = 56.0f32;
            let card_gap = 12.0f32;
            let pad_x = 14.0f32;
            let pad_y = 12.0f32;

            let card_bg = make_brush(dc, self.theme.card_surface).ok();
            let card_border = make_brush(dc, self.theme.card_border).ok();
            let zone_fill = make_brush(dc, self.theme.zone_fill).ok();
            let zone_hover = make_brush(dc, self.theme.zone_hover_fill).ok();
            let zone_border = make_brush(dc, self.theme.zone_border).ok();
            let hover_border = make_brush(dc, self.theme.accent_hover).ok();

            for (idx, tmpl) in self.templates.iter().enumerate() {
                let cx = pad_x + (idx as f32) * (card_w + card_gap);
                let cy = pad_y;
                let is_card_hovered = self.hovered_card == Some(idx);

                if is_card_hovered {
                    if let Some(ref b) = card_bg {
                        dc.FillRoundedRectangle(&d2d_rrect(cx, cy, cx + card_w, cy + card_h, 6.0), b);
                    }
                    if let Some(ref b) = card_border {
                        dc.DrawRoundedRectangle(
                            &d2d_rrect(cx, cy, cx + card_w, cy + card_h, 6.0),
                            b,
                            1.0,
                            None,
                        );
                    }
                }

                let inner = RectF::new(cx + 5.0, cy + 5.0, cx + card_w - 5.0, cy + card_h - 5.0);
                for z in tmpl.root.compute_zones(inner) {
                    let zr = d2d_rrect(
                        z.rect.left + 1.5,
                        z.rect.top + 1.5,
                        z.rect.right - 1.5,
                        z.rect.bottom - 1.5,
                        3.5,
                    );
                    let is_zone_hovered = self.hovered_zone == Some((idx, z.zone_id));
                    if is_zone_hovered {
                        if let Some(ref b) = zone_hover {
                            dc.FillRoundedRectangle(&zr, b);
                        }
                        if let Some(ref b) = hover_border {
                            dc.DrawRoundedRectangle(&zr, b, 1.25, None);
                        }
                    } else {
                        if let Some(ref b) = zone_fill {
                            dc.FillRoundedRectangle(&zr, b);
                        }
                        if let Some(ref b) = zone_border {
                            dc.DrawRoundedRectangle(&zr, b, 0.9, None);
                        }
                    }
                }
            }
        });
    }

    fn render_ghost(&self) {
        let dpi = self.monitor_dpi as f32;
        let clear = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        let _ = self.ghost_surface.draw(dpi, clear, |dc, _w, _h| unsafe {
            if let Some(gb) = self.ghost_group_bounds {
                let mut frame_tint = self.theme.bar_surface;
                frame_tint.a = 0.14;
                if let Ok(fb) = make_brush(dc, frame_tint) {
                    dc.FillRoundedRectangle(
                        &d2d_rrect(gb.left, gb.top, gb.right, gb.bottom, 8.0),
                        &fb,
                    );
                }
                if let Ok(ob) = make_brush(dc, self.theme.zone_border) {
                    dc.DrawRoundedRectangle(
                        &d2d_rrect(gb.left, gb.top, gb.right, gb.bottom, 8.0),
                        &ob,
                        1.5,
                        Some(&self.dashed_stroke),
                    );
                }
            }

            if let Some(cur) = self.ghost_current {
                let rr = d2d_rrect(cur.left + 4.0, cur.top + 4.0, cur.right - 4.0, cur.bottom - 4.0, 6.0);
                if let Ok(fill) = make_brush(dc, self.theme.ghost_fill) {
                    dc.FillRoundedRectangle(&rr, &fill);
                }
                if let Ok(border) = make_brush(dc, self.theme.ghost_border) {
                    dc.DrawRoundedRectangle(&rr, &border, 2.0, None);
                }
            }
        });
    }
}

impl Drop for SnapBarController {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.bar_hwnd);
            let _ = DestroyWindow(self.pill_hwnd);
            let _ = DestroyWindow(self.ghost_hwnd);
        }
    }
}

pub fn compute_peek_pill_bounds(work_area: RectI, dpi: u32) -> RectI {
    let w = scale_for_dpi(180, dpi);
    let h = scale_for_dpi(14, dpi);
    let margin_bottom = scale_for_dpi(4, dpi);
    let left = work_area.left + (work_area.width() - w) / 2;
    let top = work_area.bottom - h - margin_bottom;
    RectI::new(left, top, left + w, top + h)
}

pub fn is_pill_hover_hit(x: i32, y: i32, pill_rect: RectI, work_area: RectI, dpi: u32) -> bool {
    let pad_x = scale_for_dpi(28, dpi);
    let band_top = (pill_rect.top - scale_for_dpi(12, dpi)).min(work_area.bottom - scale_for_dpi(26, dpi));
    x >= pill_rect.left - pad_x
        && x <= pill_rect.right + pad_x
        && y >= band_top
        && y <= work_area.bottom + scale_for_dpi(80, dpi)
}

pub fn monitor_info_at_point(pt: POINT) -> (RectI, RectI, u32) {
    unsafe {
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, (&mut mi as *mut MONITORINFOEXW).cast()).as_bool() {
            let mut dpi_x = 96u32;
            let mut dpi_y = 96u32;
            let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
            return (
                RectI::from(mi.monitorInfo.rcMonitor),
                RectI::from(mi.monitorInfo.rcWork),
                dpi_x.max(96),
            );
        }
        (
            RectI::new(0, 0, 1920, 1080),
            RectI::new(0, 0, 1920, 1032),
            96,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peek_pill_bounds_and_hover_hit_are_centered_above_taskbar() {
        let wa = RectI::new(0, 0, 1920, 1032);
        let pr = compute_peek_pill_bounds(wa, 96);
        assert_eq!(pr.width(), 180);
        assert_eq!(pr.height(), 14);
        assert!(pr.bottom < wa.bottom);
        assert_eq!((pr.left + pr.right) / 2, 960);

        assert!(is_pill_hover_hit(960, 1020, pr, wa, 96));
        assert!(is_pill_hover_hit(960, 1055, pr, wa, 96));
        assert!(!is_pill_hover_hit(960, 500, pr, wa, 96));
        assert!(!is_pill_hover_hit(100, 1020, pr, wa, 96));
    }
}
