use crate::core::geometry::{scale_for_dpi, RectI};
use crate::sys::theme::{
    apply_dwm_backdrop, apply_dwm_corners, apply_dwm_dark_mode, ThemeColors,
};
use crate::ui::d2d::{d2d_rect, d2d_rrect, draw_text_str, make_brush, DCompContext, DCompSurface};
use crate::ui::snap_bar::monitor_info_at_point;
use std::cell::RefCell;
use std::rc::Rc;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_TRAILING,
};
use windows::Win32::Graphics::Dwm::{DWMSBT_TRANSIENTWINDOW, DWMWCP_ROUND};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, PostMessageW,
    RegisterClassExW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, GWLP_USERDATA,
    HWND_TOPMOST, SWP_NOACTIVATE, SWP_SHOWWINDOW, WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_KEYDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_SIZE, WNDCLASSEXW,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

pub const WM_KERKENEZ_CONFIG_EVENT: u32 = WM_APP + 64;
const CONFIG_CLASS: &str = "Kerkenez_Configurator";
const POPUP_WIDTH_DIP: f32 = 320.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusPillKind {
    Active,
    Paused,
    Off,
    Missing,
    Mismatch,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfiguratorState {
    pub status_kind: StatusPillKind,
    pub status_text: String,
    pub show_inline_calibrate: bool,
    pub bridge_enabled: bool,
    pub max_edge_gap_mm: f64,
    pub raycast_fallback: bool,
    pub raycast_max_angle_deg: f64,
    pub corner_deadzone_px: i32,
    pub pause_in_fullscreen: bool,
    pub bridge_while_dragging: bool,
    pub start_with_windows: bool,
    pub show_tray_icon: bool,
    pub shortcuts_added: bool,
    pub status_notice: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConfiguratorEvent {
    Closed,
    ToggleBridge,
    AdjustMaxEdgeGapMm(f64),
    ToggleRaycastFallback,
    AdjustRaycastMaxAngleDeg(f64),
    AdjustCornerDeadzonePx(i32),
    TogglePauseInFullscreen,
    ToggleBridgeWhileDragging,
    ToggleStartWithWindows,
    ToggleShowTrayIcon,
    AddShortcuts,
    ReloadDeskProfile,
    CalibrateInKerkenezDesk,
    OpenDeskFolder,
    ExitApp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitTarget {
    HeaderExit,
    InlineCalibrate,
    BridgeToggle,
    EdgeGapMinus,
    EdgeGapPlus,
    EdgeGapRow,
    RaycastMinus,
    RaycastPlus,
    RaycastToggle,
    RaycastRow,
    DeadzoneMinus,
    DeadzonePlus,
    DeadzoneRow,
    FullscreenToggle,
    DragToggle,
    StartupToggle,
    ShowTrayToggle,
    AddShortcutsButton,
    FooterReload,
    FooterCalibrate,
    FooterDeskFolder,
}

thread_local! {
    static CTRL_HWND: RefCell<HWND> = RefCell::new(HWND::default());
    static EVENT_QUEUE: RefCell<Vec<ConfiguratorEvent>> = const { RefCell::new(Vec::new()) };
    static CLASSES_REGISTERED: RefCell<bool> = const { RefCell::new(false) };
}

pub fn set_configurator_controller_hwnd(hwnd: HWND) {
    CTRL_HWND.with(|h| *h.borrow_mut() = hwnd);
}

pub fn drain_configurator_events() -> Vec<ConfiguratorEvent> {
    EVENT_QUEUE.with(|q| std::mem::take(&mut *q.borrow_mut()))
}

fn push_event(ev: ConfiguratorEvent) {
    EVENT_QUEUE.with(|q| q.borrow_mut().push(ev));
    let ctrl = CTRL_HWND.with(|h| *h.borrow());
    if !ctrl.0.is_null() {
        unsafe {
            let _ = PostMessageW(Some(ctrl), WM_KERKENEZ_CONFIG_EVENT, WPARAM(0), LPARAM(0));
        }
    }
}

fn ensure_class_registered() {
    CLASSES_REGISTERED.with(|done| {
        if *done.borrow() {
            return;
        }
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let cls_w: Vec<u16> = CONFIG_CLASS.encode_utf16().chain(Some(0)).collect();
            let _ = RegisterClassExW(&WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(config_wnd_proc),
                hInstance: hinst,
                lpszClassName: PCWSTR(cls_w.as_ptr()),
                ..Default::default()
            });
        }
        *done.borrow_mut() = true;
    });
}

// ---------------------------------------------------------------------------
// Deterministic DIP Layout Geometry (shared by render() & hit_test())
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct DipRect {
    l: f32,
    t: f32,
    r: f32,
    b: f32,
}

impl DipRect {
    #[inline]
    fn contains(self, x: f32, y: f32) -> bool {
        x >= self.l && x <= self.r && y >= self.t && y <= self.b
    }
}

struct PopupLayout {
    total_h: f32,
    header_card: DipRect,
    header_exit: DipRect,
    inline_calibrate: Option<DipRect>,
    bridge_row: DipRect,
    bridge_switch: DipRect,
    edge_gap_row: DipRect,
    edge_gap_minus: DipRect,
    edge_gap_value: DipRect,
    edge_gap_plus: DipRect,
    raycast_row: DipRect,
    raycast_minus: DipRect,
    raycast_value: DipRect,
    raycast_plus: DipRect,
    raycast_switch: DipRect,
    deadzone_row: DipRect,
    deadzone_minus: DipRect,
    deadzone_value: DipRect,
    deadzone_plus: DipRect,
    fullscreen_row: DipRect,
    fullscreen_switch: DipRect,
    drag_row: DipRect,
    drag_switch: DipRect,
    startup_row: DipRect,
    startup_switch: DipRect,
    tray_row: DipRect,
    tray_switch: DipRect,
    shortcuts_btn: DipRect,
    notice_rect: Option<DipRect>,
    footer_reload: DipRect,
    footer_calibrate: DipRect,
    footer_folder: DipRect,
    rescue_hint: DipRect,
}

fn compute_layout(state: &ConfiguratorState) -> PopupLayout {
    let w = POPUP_WIDTH_DIP;
    let pad = 14.0;
    let inner_r = w - pad;
    let mut y = 14.0;

    let card_h = if state.show_inline_calibrate {
        76.0
    } else {
        56.0
    };
    let header_card = DipRect {
        l: pad,
        t: y,
        r: inner_r,
        b: y + card_h,
    };
    let header_exit = DipRect {
        l: inner_r - 50.0,
        t: y + 7.0,
        r: inner_r - 8.0,
        b: y + 27.0,
    };
    let inline_calibrate = if state.show_inline_calibrate {
        Some(DipRect {
            l: pad + 10.0,
            t: y + 50.0,
            r: inner_r - 10.0,
            b: y + 71.0,
        })
    } else {
        None
    };
    y += card_h + 10.0;

    // Primary toggle row
    let bridge_h = 38.0;
    let bridge_row = DipRect {
        l: pad,
        t: y,
        r: inner_r,
        b: y + bridge_h,
    };
    let bridge_switch = DipRect {
        l: inner_r - 48.0,
        t: y + 9.0,
        r: inner_r - 8.0,
        b: y + 29.0,
    };
    y += bridge_h + 10.0;

    let row_h = 34.0;
    let stepper_row = |top: f32, right_edge: f32| -> (DipRect, DipRect, DipRect, DipRect) {
        let row = DipRect {
            l: pad,
            t: top,
            r: inner_r,
            b: top + row_h,
        };
        let plus = DipRect {
            l: right_edge - 24.0,
            t: top + 6.0,
            r: right_edge,
            b: top + 28.0,
        };
        let val = DipRect {
            l: plus.l - 50.0,
            t: top + 4.0,
            r: plus.l - 2.0,
            b: top + 30.0,
        };
        let minus = DipRect {
            l: val.l - 26.0,
            t: top + 6.0,
            r: val.l - 2.0,
            b: top + 28.0,
        };
        (row, minus, val, plus)
    };

    let (edge_gap_row, edge_gap_minus, edge_gap_value, edge_gap_plus) = stepper_row(y, inner_r - 4.0);
    y += row_h + 2.0;

    let raycast_switch = DipRect {
        l: inner_r - 40.0,
        t: y + 8.0,
        r: inner_r - 4.0,
        b: y + 26.0,
    };
    let (raycast_row, raycast_minus, raycast_value, raycast_plus) =
        stepper_row(y, raycast_switch.l - 8.0);
    y += row_h + 2.0;

    let (deadzone_row, deadzone_minus, deadzone_value, deadzone_plus) = stepper_row(y, inner_r - 4.0);
    y += row_h + 2.0;

    let toggle_row = |top: f32| -> (DipRect, DipRect) {
        let row = DipRect {
            l: pad,
            t: top,
            r: inner_r,
            b: top + row_h,
        };
        let sw = DipRect {
            l: inner_r - 40.0,
            t: top + 8.0,
            r: inner_r - 4.0,
            b: top + 26.0,
        };
        (row, sw)
    };

    let (fullscreen_row, fullscreen_switch) = toggle_row(y);
    y += row_h + 2.0;

    let (drag_row, drag_switch) = toggle_row(y);
    y += row_h + 2.0;

    let (startup_row, startup_switch) = toggle_row(y);
    y += row_h + 2.0;

    let (tray_row, tray_switch) = toggle_row(y);
    y += row_h + 8.0;

    let shortcuts_btn = DipRect {
        l: pad,
        t: y,
        r: inner_r,
        b: y + 30.0,
    };
    y += 30.0 + 8.0;

    let notice_rect = if state.status_notice.is_some() {
        let r = DipRect {
            l: pad,
            t: y,
            r: inner_r,
            b: y + 20.0,
        };
        y += 24.0;
        Some(r)
    } else {
        None
    };

    let gap = 6.0;
    let btn_w = (w - pad * 2.0 - gap * 2.0) / 3.0;
    let btn_h = 30.0;
    let footer_reload = DipRect {
        l: pad,
        t: y,
        r: pad + btn_w,
        b: y + btn_h,
    };
    let footer_calibrate = DipRect {
        l: footer_reload.r + gap,
        t: y,
        r: footer_reload.r + gap + btn_w,
        b: y + btn_h,
    };
    let footer_folder = DipRect {
        l: footer_calibrate.r + gap,
        t: y,
        r: inner_r,
        b: y + btn_h,
    };
    y += btn_h + 8.0;

    let rescue_hint = DipRect {
        l: pad,
        t: y,
        r: inner_r,
        b: y + 18.0,
    };
    y += 26.0;

    PopupLayout {
        total_h: y,
        header_card,
        header_exit,
        inline_calibrate,
        bridge_row,
        bridge_switch,
        edge_gap_row,
        edge_gap_minus,
        edge_gap_value,
        edge_gap_plus,
        raycast_row,
        raycast_minus,
        raycast_value,
        raycast_plus,
        raycast_switch,
        deadzone_row,
        deadzone_minus,
        deadzone_value,
        deadzone_plus,
        fullscreen_row,
        fullscreen_switch,
        drag_row,
        drag_switch,
        startup_row,
        startup_switch,
        tray_row,
        tray_switch,
        shortcuts_btn,
        notice_rect,
        footer_reload,
        footer_calibrate,
        footer_folder,
        rescue_hint,
    }
}

fn hit_test_layout(layout: &PopupLayout, x: f32, y: f32) -> Option<HitTarget> {
    if layout.header_exit.contains(x, y) {
        return Some(HitTarget::HeaderExit);
    }
    if let Some(cal) = layout.inline_calibrate {
        if cal.contains(x, y) {
            return Some(HitTarget::InlineCalibrate);
        }
    }
    if layout.bridge_row.contains(x, y) {
        return Some(HitTarget::BridgeToggle);
    }
    if layout.edge_gap_minus.contains(x, y) {
        return Some(HitTarget::EdgeGapMinus);
    }
    if layout.edge_gap_plus.contains(x, y) {
        return Some(HitTarget::EdgeGapPlus);
    }
    if layout.edge_gap_row.contains(x, y) {
        return Some(HitTarget::EdgeGapRow);
    }
    if layout.raycast_minus.contains(x, y) {
        return Some(HitTarget::RaycastMinus);
    }
    if layout.raycast_plus.contains(x, y) {
        return Some(HitTarget::RaycastPlus);
    }
    if layout.raycast_switch.contains(x, y) {
        return Some(HitTarget::RaycastToggle);
    }
    if layout.raycast_row.contains(x, y) {
        return Some(HitTarget::RaycastRow);
    }
    if layout.deadzone_minus.contains(x, y) {
        return Some(HitTarget::DeadzoneMinus);
    }
    if layout.deadzone_plus.contains(x, y) {
        return Some(HitTarget::DeadzonePlus);
    }
    if layout.deadzone_row.contains(x, y) {
        return Some(HitTarget::DeadzoneRow);
    }
    if layout.fullscreen_row.contains(x, y) {
        return Some(HitTarget::FullscreenToggle);
    }
    if layout.drag_row.contains(x, y) {
        return Some(HitTarget::DragToggle);
    }
    if layout.startup_row.contains(x, y) {
        return Some(HitTarget::StartupToggle);
    }
    if layout.tray_row.contains(x, y) {
        return Some(HitTarget::ShowTrayToggle);
    }
    if layout.shortcuts_btn.contains(x, y) {
        return Some(HitTarget::AddShortcutsButton);
    }
    if layout.footer_reload.contains(x, y) {
        return Some(HitTarget::FooterReload);
    }
    if layout.footer_calibrate.contains(x, y) {
        return Some(HitTarget::FooterCalibrate);
    }
    if layout.footer_folder.contains(x, y) {
        return Some(HitTarget::FooterDeskFolder);
    }
    None
}

/// Anchors the popup near `anchor` inside `work_area` (PerMonitorV2 physical pixels),
/// clamped strictly within `work_area` with a DPI-scaled margin.
pub fn compute_popup_rect(anchor: POINT, work_area: RectI, w_px: i32, h_px: i32, dpi: u32) -> RectI {
    let margin = scale_for_dpi(10, dpi);
    let mut left = anchor.x - w_px / 2;
    let mut top = anchor.y - h_px - margin;

    if left + w_px > work_area.right - margin {
        left = work_area.right - w_px - margin;
    }
    if left < work_area.left + margin {
        left = work_area.left + margin;
    }
    if top < work_area.top + margin {
        // Taskbar at top edge: open downward from anchor instead.
        top = anchor.y + margin;
    }
    if top + h_px > work_area.bottom - margin {
        top = work_area.bottom - h_px - margin;
    }
    if top < work_area.top + margin {
        top = work_area.top + margin;
    }
    RectI::new(left, top, left + w_px, top + h_px)
}

fn dpi_for_point(pt: POINT) -> (u32, RectI) {
    let (_mon, work, dpi) = monitor_info_at_point(pt);
    (dpi.max(96), work)
}

// ---------------------------------------------------------------------------
// Popup Window Implementation
// ---------------------------------------------------------------------------

struct ConfiguratorInner {
    hwnd: HWND,
    surface: DCompSurface,
    title_fmt: IDWriteTextFormat,
    label_fmt: IDWriteTextFormat,
    label_sm_fmt: IDWriteTextFormat,
    value_fmt: IDWriteTextFormat,
    btn_fmt: IDWriteTextFormat,
    hint_fmt: IDWriteTextFormat,
    theme: ThemeColors,
    dpi: u32,
    anchor: POINT,
    work_area: RectI,
    state: ConfiguratorState,
    hovered: Option<HitTarget>,
    tracking: bool,
}

pub struct ConfiguratorPopup {
    inner: Box<ConfiguratorInner>,
}

impl ConfiguratorPopup {
    pub fn show(
        ctx: Rc<DCompContext>,
        anchor: POINT,
        theme: ThemeColors,
        state: ConfiguratorState,
    ) -> windows::core::Result<Self> {
        let (dpi, work_area) = dpi_for_point(anchor);
        Self::create_internal(ctx, anchor, work_area, dpi, theme, state, true)
    }

    pub fn self_test_render(ctx: Rc<DCompContext>, theme: ThemeColors) -> windows::core::Result<()> {
        let state = ConfiguratorState {
            status_kind: StatusPillKind::Active,
            status_text: "Active · Desk Setup (3/3 displays)".into(),
            show_inline_calibrate: false,
            bridge_enabled: true,
            max_edge_gap_mm: 80.0,
            raycast_fallback: true,
            raycast_max_angle_deg: 35.0,
            corner_deadzone_px: 24,
            pause_in_fullscreen: true,
            bridge_while_dragging: false,
            start_with_windows: false,
            show_tray_icon: true,
            shortcuts_added: false,
            status_notice: None,
        };
        let popup = Self::create_internal(
            ctx,
            POINT { x: -32000, y: -32000 },
            RectI::new(-32400, -32400, -31400, -31600),
            96,
            theme,
            state,
            false,
        )?;
        popup.inner.render();
        drop(popup);
        Ok(())
    }

    fn create_internal(
        ctx: Rc<DCompContext>,
        anchor: POINT,
        work_area: RectI,
        dpi: u32,
        theme: ThemeColors,
        state: ConfiguratorState,
        show_window: bool,
    ) -> windows::core::Result<Self> {
        ensure_class_registered();
        let layout = compute_layout(&state);
        let w_px = scale_for_dpi(POPUP_WIDTH_DIP.round() as i32, dpi);
        let h_px = scale_for_dpi(layout.total_h.ceil() as i32, dpi);
        let rect = compute_popup_rect(anchor, work_area, w_px, h_px, dpi);

        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let cls_w: Vec<u16> = CONFIG_CLASS.encode_utf16().chain(Some(0)).collect();
            let title_w: Vec<u16> = "KerkenezWindow Configurator"
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                PCWSTR(cls_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                WS_POPUP,
                rect.left,
                rect.top,
                rect.width(),
                rect.height(),
                None,
                None,
                Some(hinst),
                None,
            )?;

            apply_dwm_dark_mode(hwnd, theme.dark_mode);
            apply_dwm_backdrop(hwnd, DWMSBT_TRANSIENTWINDOW);
            apply_dwm_corners(hwnd, DWMWCP_ROUND);

            let surface = DCompSurface::new(ctx.clone(), hwnd, w_px as u32, h_px as u32)?;
            let title_fmt = ctx.create_text_format("Segoe UI Variable Text", 14.0, true, false)?;
            let label_fmt = ctx.create_text_format("Segoe UI Variable Text", 12.5, false, false)?;
            let label_sm_fmt = ctx.create_text_format("Segoe UI Variable Text", 11.5, false, false)?;
            let value_fmt = ctx.create_text_format("Segoe UI Variable Text", 12.0, true, true)?;
            let btn_fmt = ctx.create_text_format("Segoe UI Variable Text", 11.5, false, true)?;
            let hint_fmt = ctx.create_text_format("Segoe UI Variable Text", 10.5, false, true)?;
            let _ = hint_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);

            let mut inner = Box::new(ConfiguratorInner {
                hwnd,
                surface,
                title_fmt,
                label_fmt,
                label_sm_fmt,
                value_fmt,
                btn_fmt,
                hint_fmt,
                theme,
                dpi,
                anchor,
                work_area,
                state,
                hovered: None,
                tracking: false,
            });
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                (&mut *inner as *mut ConfiguratorInner) as isize,
            );
            inner.render();
            if show_window {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    rect.left,
                    rect.top,
                    rect.width(),
                    rect.height(),
                    SWP_SHOWWINDOW,
                );
                let _ = SetForegroundWindow(hwnd);
            }
            Ok(Self { inner })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.inner.hwnd
    }

    pub fn focus(&self) {
        unsafe {
            let _ = SetForegroundWindow(self.inner.hwnd);
        }
    }

    pub fn update_state(&mut self, state: ConfiguratorState) {
        let old_h = compute_layout(&self.inner.state).total_h.ceil() as i32;
        let new_h = compute_layout(&state).total_h.ceil() as i32;
        self.inner.state = state;
        if old_h != new_h {
            let w_px = scale_for_dpi(POPUP_WIDTH_DIP.round() as i32, self.inner.dpi);
            let h_px = scale_for_dpi(new_h, self.inner.dpi);
            let rect = compute_popup_rect(
                self.inner.anchor,
                self.inner.work_area,
                w_px,
                h_px,
                self.inner.dpi,
            );
            let _ = self.inner.surface.resize(w_px as u32, h_px as u32);
            unsafe {
                let _ = SetWindowPos(
                    self.inner.hwnd,
                    Some(HWND_TOPMOST),
                    rect.left,
                    rect.top,
                    rect.width(),
                    rect.height(),
                    SWP_NOACTIVATE,
                );
            }
        }
        self.inner.render();
    }

    pub fn set_theme(&mut self, theme: ThemeColors) {
        self.inner.theme = theme;
        apply_dwm_dark_mode(self.inner.hwnd, theme.dark_mode);
        self.inner.render();
    }
}

impl Drop for ConfiguratorPopup {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.inner.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.inner.hwnd);
        }
    }
}

impl ConfiguratorInner {
    fn px_to_dip(&self, px: i32) -> f32 {
        let scale = (self.dpi as f32 / 96.0).max(0.5);
        px as f32 / scale
    }

    fn status_dot_color(&self) -> D2D1_COLOR_F {
        match self.state.status_kind {
            StatusPillKind::Active => D2D1_COLOR_F {
                r: 0.20,
                g: 0.83,
                b: 0.60,
                a: 1.0,
            },
            StatusPillKind::Paused => D2D1_COLOR_F {
                r: 0.96,
                g: 0.62,
                b: 0.04,
                a: 1.0,
            },
            StatusPillKind::Off => self.theme.text_secondary,
            StatusPillKind::Missing | StatusPillKind::Mismatch => D2D1_COLOR_F {
                r: 0.94,
                g: 0.35,
                b: 0.35,
                a: 1.0,
            },
        }
    }

    fn render(&self) {
        let layout = compute_layout(&self.state);
        let clear = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        let dpi = self.dpi as f32;
        let _ = self.surface.draw(dpi, clear, |dc, w, h| unsafe {
            let t = self.theme;
            let bg_b = make_brush(dc, t.bar_surface).ok();
            let br_b = make_brush(dc, t.bar_border).ok();
            let card_b = make_brush(dc, t.card_surface).ok();
            let card_br = make_brush(dc, t.card_border).ok();
            let hover_b = make_brush(dc, t.button_hover_bg).ok();
            let accent_b = make_brush(dc, t.accent).ok();
            let accent_hover_b = make_brush(dc, t.accent_hover).ok();
            let txt_b = make_brush(dc, t.text_primary).ok();
            let sec_b = make_brush(dc, t.text_secondary).ok();
            let track_off_b = make_brush(dc, t.zone_fill).ok();
            let knob_b = make_brush(
                dc,
                D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 0.96,
                },
            )
            .ok();

            if let Some(ref b) = bg_b {
                dc.FillRoundedRectangle(&d2d_rrect(0.5, 0.5, w - 0.5, h - 0.5, 10.0), b);
            }
            if let Some(ref b) = br_b {
                dc.DrawRoundedRectangle(&d2d_rrect(0.5, 0.5, w - 0.5, h - 0.5, 10.0), b, 1.0, None);
            }

            // 1. Header & Status Card
            let hc = layout.header_card;
            if let Some(ref b) = card_b {
                dc.FillRoundedRectangle(&d2d_rrect(hc.l, hc.t, hc.r, hc.b, 8.0), b);
            }
            if let Some(ref b) = card_br {
                dc.DrawRoundedRectangle(&d2d_rrect(hc.l, hc.t, hc.r, hc.b, 8.0), b, 1.0, None);
            }
            if let Some(ref tb) = txt_b {
                draw_text_str(
                    dc,
                    "KerkenezWindow",
                    &self.title_fmt,
                    d2d_rect(hc.l + 12.0, hc.t + 6.0, layout.header_exit.l - 6.0, hc.t + 28.0),
                    tb,
                );
            }
            let exit_hov = self.hovered == Some(HitTarget::HeaderExit);
            let exit_r = layout.header_exit;
            if exit_hov {
                if let Ok(eb) = make_brush(dc, t.close_hover_bg) {
                    dc.FillRoundedRectangle(&d2d_rrect(exit_r.l, exit_r.t, exit_r.r, exit_r.b, 5.0), &eb);
                }
            } else if let Some(ref cb) = card_b {
                dc.FillRoundedRectangle(&d2d_rrect(exit_r.l, exit_r.t, exit_r.r, exit_r.b, 5.0), cb);
                if let Some(ref cbr) = card_br {
                    dc.DrawRoundedRectangle(&d2d_rrect(exit_r.l, exit_r.t, exit_r.r, exit_r.b, 5.0), cbr, 1.0, None);
                }
            }
            let exit_txt_color = if exit_hov {
                D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.98 }
            } else {
                t.text_secondary
            };
            if let Ok(etb) = make_brush(dc, exit_txt_color) {
                draw_text_str(dc, "Quit", &self.btn_fmt, d2d_rect(exit_r.l, exit_r.t, exit_r.r, exit_r.b), &etb);
            }
            if let Ok(dot_b) = make_brush(dc, self.status_dot_color()) {
                dc.FillRoundedRectangle(
                    &d2d_rrect(hc.l + 12.0, hc.t + 35.0, hc.l + 20.0, hc.t + 43.0, 4.0),
                    &dot_b,
                );
            }
            if let Some(ref sb) = sec_b {
                draw_text_str(
                    dc,
                    &self.state.status_text,
                    &self.label_sm_fmt,
                    d2d_rect(hc.l + 26.0, hc.t + 29.0, hc.r - 10.0, hc.t + 49.0),
                    sb,
                );
            }
            if let Some(cal) = layout.inline_calibrate {
                let is_hov = self.hovered == Some(HitTarget::InlineCalibrate);
                let link_b = if is_hov {
                    accent_hover_b.as_ref()
                } else {
                    accent_b.as_ref()
                };
                if let Some(lb) = link_b {
                    draw_text_str(
                        dc,
                        "Calibrate in KerkenezDesk \u{2192}",
                        &self.label_sm_fmt,
                        d2d_rect(cal.l, cal.t, cal.r, cal.b),
                        lb,
                    );
                }
            }

            let draw_switch = |sw: DipRect, on: bool, hov: bool| {
                let r = (sw.b - sw.t) * 0.5;
                let fill = if on {
                    if hov {
                        accent_hover_b.as_ref()
                    } else {
                        accent_b.as_ref()
                    }
                } else {
                    track_off_b.as_ref()
                };
                if let Some(fb) = fill {
                    dc.FillRoundedRectangle(&d2d_rrect(sw.l, sw.t, sw.r, sw.b, r), fb);
                }
                if !on {
                    if let Some(ref br) = br_b {
                        dc.DrawRoundedRectangle(&d2d_rrect(sw.l, sw.t, sw.r, sw.b, r), br, 1.0, None);
                    }
                }
                let kr = r - 3.0;
                let cx = if on { sw.r - r } else { sw.l + r };
                let cy = (sw.t + sw.b) * 0.5;
                if let Some(ref kb) = knob_b {
                    dc.FillRoundedRectangle(
                        &d2d_rrect(cx - kr, cy - kr, cx + kr, cy + kr, kr),
                        kb,
                    );
                }
            };

            let draw_stepper_btn = |rect: DipRect, glyph: &str, hov: bool| {
                let bg = if hov {
                    hover_b.as_ref()
                } else {
                    track_off_b.as_ref()
                };
                if let Some(b) = bg {
                    dc.FillRoundedRectangle(&d2d_rrect(rect.l, rect.t, rect.r, rect.b, 5.0), b);
                }
                if let Some(ref br) = card_br {
                    dc.DrawRoundedRectangle(
                        &d2d_rrect(rect.l, rect.t, rect.r, rect.b, 5.0),
                        br,
                        1.0,
                        None,
                    );
                }
                if let Some(ref tb) = txt_b {
                    draw_text_str(
                        dc,
                        glyph,
                        &self.value_fmt,
                        d2d_rect(rect.l, rect.t - 1.0, rect.r, rect.b),
                        tb,
                    );
                }
            };

            // 2. Primary Toggle: 3D Cursor Bridge
            let br = layout.bridge_row;
            if let Some(ref cb) = if self.hovered == Some(HitTarget::BridgeToggle) {
                hover_b.clone()
            } else {
                card_b.clone()
            } {
                dc.FillRoundedRectangle(&d2d_rrect(br.l, br.t, br.r, br.b, 7.0), cb);
            }
            if let Some(ref cb) = card_br {
                dc.DrawRoundedRectangle(&d2d_rrect(br.l, br.t, br.r, br.b, 7.0), cb, 1.0, None);
            }
            if let Some(ref tb) = txt_b {
                draw_text_str(
                    dc,
                    "3D Cursor Bridge",
                    &self.title_fmt,
                    d2d_rect(br.l + 10.0, br.t, layout.bridge_switch.l - 8.0, br.b),
                    tb,
                );
            }
            draw_switch(
                layout.bridge_switch,
                self.state.bridge_enabled,
                self.hovered == Some(HitTarget::BridgeToggle),
            );

            // 3. Core Settings (6 rows)
            // Row 1: Edge gap tolerance
            if let Some(ref tb) = txt_b {
                draw_text_str(
                    dc,
                    "Edge gap tolerance",
                    &self.label_fmt,
                    d2d_rect(
                        layout.edge_gap_row.l + 4.0,
                        layout.edge_gap_row.t,
                        layout.edge_gap_minus.l - 6.0,
                        layout.edge_gap_row.b,
                    ),
                    tb,
                );
            }
            draw_stepper_btn(
                layout.edge_gap_minus,
                "\u{2212}",
                self.hovered == Some(HitTarget::EdgeGapMinus),
            );
            if let Some(ref tb) = txt_b {
                draw_text_str(
                    dc,
                    &format!("{:.0} mm", self.state.max_edge_gap_mm),
                    &self.value_fmt,
                    d2d_rect(
                        layout.edge_gap_value.l,
                        layout.edge_gap_value.t,
                        layout.edge_gap_value.r,
                        layout.edge_gap_value.b,
                    ),
                    tb,
                );
            }
            draw_stepper_btn(
                layout.edge_gap_plus,
                "+",
                self.hovered == Some(HitTarget::EdgeGapPlus),
            );

            // Row 2: Jump across air gaps (stepper + toggle)
            if let Some(ref tb) = txt_b {
                draw_text_str(
                    dc,
                    "Air gap jump",
                    &self.label_fmt,
                    d2d_rect(
                        layout.raycast_row.l + 4.0,
                        layout.raycast_row.t,
                        layout.raycast_minus.l - 6.0,
                        layout.raycast_row.b,
                    ),
                    tb,
                );
            }
            draw_stepper_btn(
                layout.raycast_minus,
                "\u{2212}",
                self.hovered == Some(HitTarget::RaycastMinus),
            );
            if let Some(ref vb) = if self.state.raycast_fallback {
                txt_b.clone()
            } else {
                sec_b.clone()
            } {
                draw_text_str(
                    dc,
                    &format!("{:.0}\u{00B0}", self.state.raycast_max_angle_deg),
                    &self.value_fmt,
                    d2d_rect(
                        layout.raycast_value.l,
                        layout.raycast_value.t,
                        layout.raycast_value.r,
                        layout.raycast_value.b,
                    ),
                    vb,
                );
            }
            draw_stepper_btn(
                layout.raycast_plus,
                "+",
                self.hovered == Some(HitTarget::RaycastPlus),
            );
            draw_switch(
                layout.raycast_switch,
                self.state.raycast_fallback,
                self.hovered == Some(HitTarget::RaycastToggle),
            );

            // Row 3: Corner deadzone
            if let Some(ref tb) = txt_b {
                draw_text_str(
                    dc,
                    "Corner deadzone",
                    &self.label_fmt,
                    d2d_rect(
                        layout.deadzone_row.l + 4.0,
                        layout.deadzone_row.t,
                        layout.deadzone_minus.l - 6.0,
                        layout.deadzone_row.b,
                    ),
                    tb,
                );
            }
            draw_stepper_btn(
                layout.deadzone_minus,
                "\u{2212}",
                self.hovered == Some(HitTarget::DeadzoneMinus),
            );
            if let Some(ref tb) = txt_b {
                draw_text_str(
                    dc,
                    &format!("{} px", self.state.corner_deadzone_px),
                    &self.value_fmt,
                    d2d_rect(
                        layout.deadzone_value.l,
                        layout.deadzone_value.t,
                        layout.deadzone_value.r,
                        layout.deadzone_value.b,
                    ),
                    tb,
                );
            }
            draw_stepper_btn(
                layout.deadzone_plus,
                "+",
                self.hovered == Some(HitTarget::DeadzonePlus),
            );

            // Rows 4-6: Toggle rows
            let draw_toggle_row =
                |row: DipRect, sw: DipRect, label: &str, on: bool, target: HitTarget| {
                    let hov = self.hovered == Some(target);
                    if hov {
                        if let Some(ref hb) = hover_b {
                            dc.FillRoundedRectangle(&d2d_rrect(row.l, row.t + 1.0, row.r, row.b - 1.0, 6.0), hb);
                        }
                    }
                    if let Some(ref tb) = txt_b {
                        draw_text_str(
                            dc,
                            label,
                            &self.label_fmt,
                            d2d_rect(row.l + 4.0, row.t, sw.l - 8.0, row.b),
                            tb,
                        );
                    }
                    draw_switch(sw, on, hov);
                };
            draw_toggle_row(
                layout.fullscreen_row,
                layout.fullscreen_switch,
                "Pause in fullscreen apps",
                self.state.pause_in_fullscreen,
                HitTarget::FullscreenToggle,
            );
            draw_toggle_row(
                layout.drag_row,
                layout.drag_switch,
                "Allow while dragging windows",
                self.state.bridge_while_dragging,
                HitTarget::DragToggle,
            );
            draw_toggle_row(
                layout.startup_row,
                layout.startup_switch,
                "Start with Windows",
                self.state.start_with_windows,
                HitTarget::StartupToggle,
            );
            draw_toggle_row(
                layout.tray_row,
                layout.tray_switch,
                "Show system tray icon",
                self.state.show_tray_icon,
                HitTarget::ShowTrayToggle,
            );

            // Start Menu & Desktop Shortcuts button
            {
                let sb_rect = layout.shortcuts_btn;
                let hov = self.hovered == Some(HitTarget::AddShortcutsButton);
                let bg = if hov {
                    hover_b.as_ref()
                } else {
                    card_b.as_ref()
                };
                if let Some(b) = bg {
                    dc.FillRoundedRectangle(
                        &d2d_rrect(sb_rect.l, sb_rect.t, sb_rect.r, sb_rect.b, 6.0),
                        b,
                    );
                }
                if self.state.shortcuts_added {
                    if let Ok(ok_br) = make_brush(
                        dc,
                        D2D1_COLOR_F {
                            r: 0.20,
                            g: 0.83,
                            b: 0.60,
                            a: 0.55,
                        },
                    ) {
                        dc.DrawRoundedRectangle(
                            &d2d_rrect(sb_rect.l, sb_rect.t, sb_rect.r, sb_rect.b, 6.0),
                            &ok_br,
                            1.0,
                            None,
                        );
                    }
                } else if let Some(ref br) = card_br {
                    dc.DrawRoundedRectangle(
                        &d2d_rrect(sb_rect.l, sb_rect.t, sb_rect.r, sb_rect.b, 6.0),
                        br,
                        1.0,
                        None,
                    );
                }
                let label = if self.state.shortcuts_added {
                    "Start Menu & Desktop Shortcuts Added \u{2713}"
                } else {
                    "Add Start Menu & Desktop Shortcuts"
                };
                if let Some(ref tb) = txt_b {
                    draw_text_str(
                        dc,
                        label,
                        &self.btn_fmt,
                        d2d_rect(sb_rect.l, sb_rect.t, sb_rect.r, sb_rect.b),
                        tb,
                    );
                }
            }

            // Optional unobtrusive notice
            if let (Some(nr), Some(ref msg)) = (layout.notice_rect, &self.state.status_notice) {
                if let Some(ref sb) = sec_b {
                    draw_text_str(
                        dc,
                        msg,
                        &self.hint_fmt,
                        d2d_rect(nr.l, nr.t, nr.r, nr.b),
                        sb,
                    );
                }
            }

            // 4. Footer buttons
            let draw_btn = |r: DipRect, label: &str, target: HitTarget| {
                let hov = self.hovered == Some(target);
                let bg = if hov {
                    hover_b.as_ref()
                } else {
                    card_b.as_ref()
                };
                if let Some(b) = bg {
                    dc.FillRoundedRectangle(&d2d_rrect(r.l, r.t, r.r, r.b, 6.0), b);
                }
                if let Some(ref br) = card_br {
                    dc.DrawRoundedRectangle(&d2d_rrect(r.l, r.t, r.r, r.b, 6.0), br, 1.0, None);
                }
                if let Some(ref tb) = txt_b {
                    draw_text_str(dc, label, &self.btn_fmt, d2d_rect(r.l, r.t, r.r, r.b), tb);
                }
            };
            draw_btn(layout.footer_reload, "Reload", HitTarget::FooterReload);
            draw_btn(
                layout.footer_calibrate,
                "Calibrate...",
                HitTarget::FooterCalibrate,
            );
            draw_btn(
                layout.footer_folder,
                "Desk Folder",
                HitTarget::FooterDeskFolder,
            );

            // Rescue hint
            if let Some(ref sb) = sec_b {
                let _ = self.hint_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
                draw_text_str(
                    dc,
                    "Rescue: Ctrl+Alt+Shift+M",
                    &self.hint_fmt,
                    d2d_rect(
                        layout.rescue_hint.l,
                        layout.rescue_hint.t,
                        layout.rescue_hint.r,
                        layout.rescue_hint.b,
                    ),
                    sb,
                );
            }
            let _ = self.value_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = self.title_fmt.SetTextAlignment(
                windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            let _ = DWRITE_TEXT_ALIGNMENT_TRAILING;
        });
    }
}

unsafe extern "system" fn config_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ConfiguratorInner;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let inner = &mut *ptr;

    match msg {
        WM_MOUSEMOVE => {
            if !inner.tracking {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
                inner.tracking = true;
            }
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let layout = compute_layout(&inner.state);
            let hit = hit_test_layout(&layout, inner.px_to_dip(x), inner.px_to_dip(y));
            if hit != inner.hovered {
                inner.hovered = hit;
                inner.render();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            inner.tracking = false;
            if inner.hovered.take().is_some() {
                inner.render();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let layout = compute_layout(&inner.state);
            if let Some(hit) = hit_test_layout(&layout, inner.px_to_dip(x), inner.px_to_dip(y)) {
                let ev = match hit {
                    HitTarget::HeaderExit => Some(ConfiguratorEvent::ExitApp),
                    HitTarget::InlineCalibrate | HitTarget::FooterCalibrate => {
                        Some(ConfiguratorEvent::CalibrateInKerkenezDesk)
                    }
                    HitTarget::BridgeToggle => Some(ConfiguratorEvent::ToggleBridge),
                    HitTarget::EdgeGapMinus => Some(ConfiguratorEvent::AdjustMaxEdgeGapMm(-10.0)),
                    HitTarget::EdgeGapPlus => Some(ConfiguratorEvent::AdjustMaxEdgeGapMm(10.0)),
                    HitTarget::RaycastMinus => {
                        Some(ConfiguratorEvent::AdjustRaycastMaxAngleDeg(-5.0))
                    }
                    HitTarget::RaycastPlus => {
                        Some(ConfiguratorEvent::AdjustRaycastMaxAngleDeg(5.0))
                    }
                    HitTarget::RaycastToggle => Some(ConfiguratorEvent::ToggleRaycastFallback),
                    HitTarget::DeadzoneMinus => Some(ConfiguratorEvent::AdjustCornerDeadzonePx(-4)),
                    HitTarget::DeadzonePlus => Some(ConfiguratorEvent::AdjustCornerDeadzonePx(4)),
                    HitTarget::FullscreenToggle => Some(ConfiguratorEvent::TogglePauseInFullscreen),
                    HitTarget::DragToggle => Some(ConfiguratorEvent::ToggleBridgeWhileDragging),
                    HitTarget::StartupToggle => Some(ConfiguratorEvent::ToggleStartWithWindows),
                    HitTarget::ShowTrayToggle => Some(ConfiguratorEvent::ToggleShowTrayIcon),
                    HitTarget::AddShortcutsButton => Some(ConfiguratorEvent::AddShortcuts),
                    HitTarget::FooterReload => Some(ConfiguratorEvent::ReloadDeskProfile),
                    HitTarget::FooterDeskFolder => Some(ConfiguratorEvent::OpenDeskFolder),
                    HitTarget::EdgeGapRow | HitTarget::RaycastRow | HitTarget::DeadzoneRow => None,
                };
                if let Some(e) = ev {
                    push_event(e);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            let dir = if delta > 0 { 1 } else if delta < 0 { -1 } else { 0 };
            if dir != 0 {
                let pt = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                let mut local = pt;
                let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut local);
                let layout = compute_layout(&inner.state);
                match hit_test_layout(&layout, inner.px_to_dip(local.x), inner.px_to_dip(local.y)) {
                    Some(HitTarget::EdgeGapRow | HitTarget::EdgeGapMinus | HitTarget::EdgeGapPlus) => {
                        push_event(ConfiguratorEvent::AdjustMaxEdgeGapMm(dir as f64 * 10.0));
                    }
                    Some(HitTarget::RaycastRow | HitTarget::RaycastMinus | HitTarget::RaycastPlus) => {
                        push_event(ConfiguratorEvent::AdjustRaycastMaxAngleDeg(dir as f64 * 5.0));
                    }
                    Some(HitTarget::DeadzoneRow | HitTarget::DeadzoneMinus | HitTarget::DeadzonePlus) => {
                        push_event(ConfiguratorEvent::AdjustCornerDeadzonePx(dir * 4));
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                push_event(ConfiguratorEvent::Closed);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                push_event(ConfiguratorEvent::Closed);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            inner.render();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_state(show_cal: bool, notice: Option<&str>) -> ConfiguratorState {
        ConfiguratorState {
            status_kind: if show_cal {
                StatusPillKind::Missing
            } else {
                StatusPillKind::Active
            },
            status_text: "Active".into(),
            show_inline_calibrate: show_cal,
            bridge_enabled: true,
            max_edge_gap_mm: 80.0,
            raycast_fallback: true,
            raycast_max_angle_deg: 35.0,
            corner_deadzone_px: 24,
            pause_in_fullscreen: true,
            bridge_while_dragging: false,
            start_with_windows: false,
            show_tray_icon: true,
            shortcuts_added: false,
            status_notice: notice.map(|s| s.to_string()),
        }
    }

    #[test]
    fn compute_popup_rect_clamps_across_dpi_and_negative_secondary_monitor() {
        for dpi in [96u32, 120, 144] {
            let w = scale_for_dpi(320, dpi);
            let h = scale_for_dpi(380, dpi);
            let margin = scale_for_dpi(10, dpi);

            // Primary bottom-right corner
            let primary = RectI::new(0, 0, 2560, 1528);
            let r = compute_popup_rect(POINT { x: 2540, y: 1528 }, primary, w, h, dpi);
            assert!(r.left >= primary.left + margin);
            assert!(r.right <= primary.right - margin);
            assert!(r.top >= primary.top + margin);
            assert!(r.bottom <= primary.bottom - margin);

            // Negative-coordinate secondary monitor bottom-left corner
            let secondary = RectI::new(-2560, 0, 0, 1528);
            let r2 = compute_popup_rect(POINT { x: -2550, y: 1520 }, secondary, w, h, dpi);
            assert!(r2.left >= secondary.left + margin);
            assert!(r2.right <= secondary.right - margin);
            assert!(r2.top >= secondary.top + margin);
            assert!(r2.bottom <= secondary.bottom - margin);

            // Top-edge taskbar anchor opens downward
            let r3 = compute_popup_rect(POINT { x: 1200, y: 40 }, primary, w, h, dpi);
            assert!(r3.top >= 40);
            assert!(r3.bottom <= primary.bottom - margin);
        }
    }

    #[test]
    fn hit_test_covers_all_controls_accurately() {
        let s = sample_state(true, Some("Notice"));
        let l = compute_layout(&s);
        let mid = |r: DipRect| ((r.l + r.r) * 0.5, (r.t + r.b) * 0.5);

        let cal = l.inline_calibrate.unwrap();
        assert_eq!(hit_test_layout(&l, mid(l.header_exit).0, mid(l.header_exit).1), Some(HitTarget::HeaderExit));
        assert_eq!(hit_test_layout(&l, mid(cal).0, mid(cal).1), Some(HitTarget::InlineCalibrate));
        assert_eq!(hit_test_layout(&l, mid(l.bridge_switch).0, mid(l.bridge_switch).1), Some(HitTarget::BridgeToggle));
        assert_eq!(hit_test_layout(&l, mid(l.edge_gap_minus).0, mid(l.edge_gap_minus).1), Some(HitTarget::EdgeGapMinus));
        assert_eq!(hit_test_layout(&l, mid(l.edge_gap_plus).0, mid(l.edge_gap_plus).1), Some(HitTarget::EdgeGapPlus));
        assert_eq!(hit_test_layout(&l, mid(l.raycast_minus).0, mid(l.raycast_minus).1), Some(HitTarget::RaycastMinus));
        assert_eq!(hit_test_layout(&l, mid(l.raycast_plus).0, mid(l.raycast_plus).1), Some(HitTarget::RaycastPlus));
        assert_eq!(hit_test_layout(&l, mid(l.raycast_switch).0, mid(l.raycast_switch).1), Some(HitTarget::RaycastToggle));
        assert_eq!(hit_test_layout(&l, mid(l.deadzone_minus).0, mid(l.deadzone_minus).1), Some(HitTarget::DeadzoneMinus));
        assert_eq!(hit_test_layout(&l, mid(l.deadzone_plus).0, mid(l.deadzone_plus).1), Some(HitTarget::DeadzonePlus));
        assert_eq!(hit_test_layout(&l, mid(l.fullscreen_switch).0, mid(l.fullscreen_switch).1), Some(HitTarget::FullscreenToggle));
        assert_eq!(hit_test_layout(&l, mid(l.drag_switch).0, mid(l.drag_switch).1), Some(HitTarget::DragToggle));
        assert_eq!(hit_test_layout(&l, mid(l.startup_switch).0, mid(l.startup_switch).1), Some(HitTarget::StartupToggle));
        assert_eq!(hit_test_layout(&l, mid(l.tray_switch).0, mid(l.tray_switch).1), Some(HitTarget::ShowTrayToggle));
        assert_eq!(hit_test_layout(&l, mid(l.shortcuts_btn).0, mid(l.shortcuts_btn).1), Some(HitTarget::AddShortcutsButton));
        assert_eq!(hit_test_layout(&l, mid(l.footer_reload).0, mid(l.footer_reload).1), Some(HitTarget::FooterReload));
        assert_eq!(hit_test_layout(&l, mid(l.footer_calibrate).0, mid(l.footer_calibrate).1), Some(HitTarget::FooterCalibrate));
        assert_eq!(hit_test_layout(&l, mid(l.footer_folder).0, mid(l.footer_folder).1), Some(HitTarget::FooterDeskFolder));
    }
}
