use crate::core::geometry::{scale_for_dpi, RectI, TOP_BAR_HEIGHT_96};
use crate::core::layout::{LayoutTemplate, RectF, SplitAxis};
use crate::sys::theme::{apply_dwm_backdrop, apply_dwm_corners, apply_dwm_dark_mode, ThemeColors};
use crate::sys::window_ops::is_restacking;
use crate::ui::d2d::{d2d_rect, d2d_rrect, draw_text_str, make_brush, DCompContext, DCompSurface};
use crate::ui::icon::{destroy_hicon, set_window_app_user_model_id, CompositeIcons};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::DirectWrite::{IDWriteTextFormat, DWRITE_TEXT_ALIGNMENT_TRAILING};
use windows::Win32::Graphics::Dwm::{DWMSBT_TRANSIENTWINDOW, DWMWCP_ROUND};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, ScreenToClient, HBRUSH,
    MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TME_NONCLIENT,
    TRACKMOUSEEVENT, VK_ESCAPE, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos,
    GetForegroundWindow, GetWindowLongPtrW, IsIconic, IsZoomed, LoadCursorW, LoadIconW,
    PostMessageW, RegisterClassExW, SendMessageW, SetCursor, SetLayeredWindowAttributes,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA,
    HICON, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTMAXBUTTON,
    HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, HWND_TOPMOST, ICON_BIG, ICON_SMALL, IDC_ARROW,
    IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, LWA_ALPHA, MINMAXINFO, NCCALCSIZE_PARAMS,
    SC_SIZE, SIZE_MAXIMIZED, SIZE_MINIMIZED, SIZE_RESTORED, SM_CXPADDEDBORDER, SM_CXSIZEFRAME,
    SM_CYSIZEFRAME, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SW_HIDE, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOWNOACTIVATE, WINDOWPOS,
    WM_ACTIVATE, WM_APP, WM_CAPTURECHANGED, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ENTERSIZEMOVE,
    WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_NCCALCSIZE, WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP,
    WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_PAINT, WM_SETCURSOR, WM_SETICON, WM_SIZE, WM_SIZING,
    WM_SYSCOMMAND, WM_WINDOWPOSCHANGED, WMSZ_BOTTOM, WMSZ_BOTTOMLEFT, WMSZ_BOTTOMRIGHT, WMSZ_LEFT,
    WMSZ_RIGHT, WMSZ_TOP, WMSZ_TOPLEFT, WMSZ_TOPRIGHT, WNDCLASSEXW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_OVERLAPPEDWINDOW, WS_POPUP,
};

pub const WM_KERKENEZ_PROCESS_EVENTS: u32 = WM_APP + 1;
pub const WM_KERKENEZ_FRAME_SYNC: u32 = WM_APP + 2;
pub const WM_KERKENEZ_RESTACK: u32 = WM_APP + 4;
pub const WM_KERKENEZ_SPLITTER_DRAG: u32 = WM_APP + 5;

const FRAME_CLASS: &str = "Kerkenez_GroupFrame";
const SPLITTER_CLASS: &str = "Kerkenez_SplitterStrip";
const EDGE_CLASS: &str = "Kerkenez_ResizeEdge";
const MENU_CLASS: &str = "Kerkenez_GroupMenu";
const LAYOUT_PICKER_CLASS: &str = "Kerkenez_LayoutPicker";

#[derive(Debug, Clone)]
pub enum UiEvent {
    FrameBoundsChanged { group_id: u64 },
    FrameSizeMoveEnded { group_id: u64 },
    FrameMinimized { group_id: u64 },
    FrameRestored { group_id: u64 },
    FrameActivated { group_id: u64 },
    FrameDpiChanged { group_id: u64, suggested: RectI },
    ResizeLimitPressure { group_id: u64, overshoot_x: i32, overshoot_y: i32 },
    OpenGroupMenu { group_id: u64, anchor_x: i32, anchor_y: i32 },
    UnfuseGroup { group_id: u64 },
    CloseGroup { group_id: u64 },
    SplitterDragEnd { group_id: u64 },
    MenuAction { group_id: u64, action: GroupMenuAction },
    SelectLayout { group_id: u64, template_id: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupMenuAction {
    OpenLayoutPicker,
    SaveWorkspace,
    SwapPanes,
    ReplaceActivePane,
    DetachActivePane,
    ToggleAlwaysOnTop,
    UnfuseGroup,
    CloseAllPanes,
}

thread_local! {
    static UI_EVENTS: RefCell<VecDeque<UiEvent>> = RefCell::new(VecDeque::new());
    static CONTROLLER_HWND: RefCell<HWND> = RefCell::new(HWND::default());
    static CLASSES_INIT: RefCell<bool> = const { RefCell::new(false) };
}

pub fn set_ui_controller_hwnd(hwnd: HWND) {
    CONTROLLER_HWND.with(|c| *c.borrow_mut() = hwnd);
}

pub fn push_ui_event(ev: UiEvent) {
    UI_EVENTS.with(|q| q.borrow_mut().push_back(ev));
    let ctrl = CONTROLLER_HWND.with(|c| *c.borrow());
    if !ctrl.0.is_null() {
        unsafe {
            let _ = PostMessageW(Some(ctrl), WM_KERKENEZ_PROCESS_EVENTS, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn drain_ui_events() -> Vec<UiEvent> {
    UI_EVENTS.with(|q| q.borrow_mut().drain(..).collect())
}

fn ensure_frame_classes() {
    CLASSES_INIT.with(|init| {
        if *init.borrow() {
            return;
        }
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();

            let f_cls: Vec<u16> = FRAME_CLASS.encode_utf16().chain(Some(0)).collect();
            let s_cls: Vec<u16> = SPLITTER_CLASS.encode_utf16().chain(Some(0)).collect();
            let e_cls: Vec<u16> = EDGE_CLASS.encode_utf16().chain(Some(0)).collect();
            let m_cls: Vec<u16> = MENU_CLASS.encode_utf16().chain(Some(0)).collect();
            let lp_cls: Vec<u16> = LAYOUT_PICKER_CLASS.encode_utf16().chain(Some(0)).collect();

            let arrow_cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            let app_icon = LoadIconW(Some(hinst), PCWSTR(1 as *const u16)).unwrap_or_default();

            let _ = RegisterClassExW(&WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(frame_wnd_proc),
                hInstance: hinst,
                hIcon: app_icon,
                hIconSm: app_icon,
                hCursor: arrow_cursor,
                hbrBackground: HBRUSH::default(),
                lpszClassName: PCWSTR(f_cls.as_ptr()),
                ..Default::default()
            });

            let _ = RegisterClassExW(&WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(splitter_wnd_proc),
                hInstance: hinst,
                hbrBackground: HBRUSH::default(),
                lpszClassName: PCWSTR(s_cls.as_ptr()),
                ..Default::default()
            });

            let _ = RegisterClassExW(&WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(edge_wnd_proc),
                hInstance: hinst,
                hbrBackground: HBRUSH::default(),
                lpszClassName: PCWSTR(e_cls.as_ptr()),
                ..Default::default()
            });

            let _ = RegisterClassExW(&WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(menu_wnd_proc),
                hInstance: hinst,
                hCursor: arrow_cursor,
                hbrBackground: HBRUSH::default(),
                lpszClassName: PCWSTR(m_cls.as_ptr()),
                ..Default::default()
            });

            let _ = RegisterClassExW(&WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(layout_picker_wnd_proc),
                hInstance: hinst,
                hCursor: arrow_cursor,
                hbrBackground: HBRUSH::default(),
                lpszClassName: PCWSTR(lp_cls.as_ptr()),
                ..Default::default()
            });
        }
        *init.borrow_mut() = true;
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptionBtn {
    GroupMenu = 0,
    Minimize = 1,
    Maximize = 2,
    Close = 3,
}

// ---------------------------------------------------------------------------
// Host Group Frame Window (Unified Top Bar + Body Backdrop + Outer Resize + Live Drag)
// ---------------------------------------------------------------------------

struct FrameInner {
    group_id: u64,
    hwnd: HWND,
    surface: DCompSurface,
    title_fmt: IDWriteTextFormat,
    icon_fmt: IDWriteTextFormat,
    theme: ThemeColors,
    dpi: u32,
    width_px: i32,
    height_px: i32,
    surface_h_px: i32,
    min_frame_w: i32,
    min_frame_h: i32,
    title: String,
    is_maximized: bool,
    is_minimized: bool,
    hovered_btn: Option<CaptionBtn>,
    tracking_mouse: bool,
    tracking_nc_mouse: bool,
    max_btn_pressed: bool,
    last_pressure_x: i32,
    last_pressure_y: i32,
    big_icon: Option<HICON>,
    small_icon: Option<HICON>,
}

pub struct GroupFrameWindow {
    inner: Box<FrameInner>,
}

impl GroupFrameWindow {
    pub fn new(
        ctx: Rc<DCompContext>,
        group_id: u64,
        bounds: RectI,
        dpi: u32,
        theme: ThemeColors,
        title: String,
    ) -> windows::core::Result<Self> {
        ensure_frame_classes();
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let cls_w: Vec<u16> = FRAME_CLASS.encode_utf16().chain(Some(0)).collect();
            let title_w: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();

            let eff_dpi = dpi.max(96);
            let w_px = bounds.width().max(320);
            let h_px = bounds.height().max(240);
            let cap_h_px = scale_for_dpi(TOP_BAR_HEIGHT_96, eff_dpi);

            let hwnd = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP,
                PCWSTR(cls_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                bounds.left,
                bounds.top,
                w_px,
                h_px,
                None,
                None,
                Some(hinst),
                None,
            )?;

            apply_dwm_dark_mode(hwnd, theme.dark_mode);
            apply_dwm_corners(hwnd, DWMWCP_ROUND);
            set_window_app_user_model_id(hwnd, &format!("KerkenezWindow.Group.{group_id}"));

            let surface = DCompSurface::new(ctx.clone(), hwnd, w_px as u32, cap_h_px as u32)?;
            let title_fmt = ctx.create_text_format("Segoe UI Variable Text", 12.5, false, false)?;
            let icon_fmt = ctx.create_text_format("Segoe Fluent Icons", 10.5, false, true)?;

            let mut inner = Box::new(FrameInner {
                group_id,
                hwnd,
                surface,
                title_fmt,
                icon_fmt,
                theme,
                dpi: eff_dpi,
                width_px: w_px,
                height_px: h_px,
                surface_h_px: cap_h_px,
                min_frame_w: scale_for_dpi(320, eff_dpi),
                min_frame_h: scale_for_dpi(240, eff_dpi),
                title,
                is_maximized: false,
                is_minimized: false,
                hovered_btn: None,
                tracking_mouse: false,
                tracking_nc_mouse: false,
                max_btn_pressed: false,
                last_pressure_x: 0,
                last_pressure_y: 0,
                big_icon: None,
                small_icon: None,
            });

            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                (&mut *inner as *mut FrameInner) as isize,
            );

            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
            );
            inner.render();
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);

            Ok(Self { inner })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.inner.hwnd
    }

    pub fn dpi(&self) -> u32 {
        self.inner.dpi
    }

    pub fn set_dpi(&mut self, dpi: u32) {
        let eff = dpi.max(96);
        if self.inner.dpi != eff {
            self.inner.dpi = eff;
            let cap_h_px = scale_for_dpi(TOP_BAR_HEIGHT_96, eff);
            if cap_h_px != self.inner.surface_h_px {
                self.inner.surface_h_px = cap_h_px;
                let _ = self
                    .inner
                    .surface
                    .resize(self.inner.width_px.max(1) as u32, cap_h_px.max(1) as u32);
            }
            self.inner.render();
        }
    }

    pub fn is_minimized(&self) -> bool {
        self.inner.is_minimized
    }

    pub fn is_maximized_native(&self) -> bool {
        unsafe { IsZoomed(self.inner.hwnd).as_bool() }
    }

    pub fn group_menu_anchor_screen(&self) -> (i32, i32) {
        self.inner.btn_anchor_screen(CaptionBtn::GroupMenu)
    }

    pub fn set_min_size(&mut self, min_w: i32, min_h: i32) {
        self.inner.min_frame_w = min_w.max(scale_for_dpi(260, self.inner.dpi));
        self.inner.min_frame_h = min_h.max(scale_for_dpi(180, self.inner.dpi));
    }

    pub fn set_bounds(&mut self, bounds: RectI) {
        let w = bounds.width().max(self.inner.min_frame_w);
        let h = bounds.height().max(self.inner.min_frame_h);
        let cap_h_px = scale_for_dpi(TOP_BAR_HEIGHT_96, self.inner.dpi);
        let surface_changed = w != self.inner.width_px || cap_h_px != self.inner.surface_h_px;
        unsafe {
            let _ = SetWindowPos(
                self.inner.hwnd,
                None,
                bounds.left,
                bounds.top,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
        self.inner.width_px = w;
        self.inner.height_px = h;
        if surface_changed {
            self.inner.surface_h_px = cap_h_px;
            let _ = self.inner.surface.resize(w as u32, cap_h_px as u32);
            self.inner.render();
        }
    }

    pub fn client_bounds_screen(&self) -> RectI {
        unsafe {
            let mut cr = RECT::default();
            let _ = GetClientRect(self.inner.hwnd, &mut cr);
            let mut tl = POINT {
                x: cr.left,
                y: cr.top,
            };
            let mut br = POINT {
                x: cr.right,
                y: cr.bottom,
            };
            let _ = ClientToScreen(self.inner.hwnd, &mut tl);
            let _ = ClientToScreen(self.inner.hwnd, &mut br);
            RectI::new(tl.x, tl.y, br.x, br.y)
        }
    }

    pub fn body_bounds_screen(&self) -> RectI {
        let wr = self.client_bounds_screen();
        let cap_h = scale_for_dpi(TOP_BAR_HEIGHT_96, self.inner.dpi);
        RectI::new(
            wr.left + 1,
            (wr.top + cap_h).min(wr.bottom),
            (wr.right - 1).max(wr.left + 1),
            (wr.bottom - 1).max(wr.top + cap_h + 1),
        )
    }

    pub fn set_title(&mut self, title: String) {
        if self.inner.title == title {
            return;
        }
        self.inner.title = title.clone();
        unsafe {
            let w: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(
                self.inner.hwnd,
                PCWSTR(w.as_ptr()),
            );
        }
        self.inner.render();
    }

    pub fn set_theme(&mut self, theme: ThemeColors) {
        self.inner.theme = theme;
        apply_dwm_dark_mode(self.inner.hwnd, theme.dark_mode);
        self.inner.render();
    }

    pub fn set_taskbar_icons(&mut self, icons: Option<CompositeIcons>) {
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let fallback = LoadIconW(Some(hinst), PCWSTR(1 as *const u16)).unwrap_or_default();
            let (big_h, small_h, next_big, next_small) = match icons {
                Some(ic) => (ic.big, ic.small, Some(ic.big), Some(ic.small)),
                None => (fallback, fallback, None, None),
            };
            let _ = SendMessageW(
                self.inner.hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(big_h.0 as isize)),
            );
            let _ = SendMessageW(
                self.inner.hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(small_h.0 as isize)),
            );
            if let Some(old) = self.inner.big_icon.take() {
                destroy_hicon(old);
            }
            if let Some(old) = self.inner.small_icon.take() {
                destroy_hicon(old);
            }
            self.inner.big_icon = next_big;
            self.inner.small_icon = next_small;
        }
    }

    pub fn monitor_work_area(&self) -> RectI {
        unsafe {
            let hmon = MonitorFromWindow(self.inner.hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                RectI::from(mi.rcWork)
            } else {
                RectI::new(0, 0, 1920, 1032)
            }
        }
    }
}

impl Drop for GroupFrameWindow {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.inner.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.inner.hwnd);
        }
        if let Some(old) = self.inner.big_icon.take() {
            destroy_hicon(old);
        }
        if let Some(old) = self.inner.small_icon.take() {
            destroy_hicon(old);
        }
    }
}

impl FrameInner {
    fn hit_test_caption_btn(&self, local_x: i32, local_y: i32) -> Option<CaptionBtn> {
        let cap_h = scale_for_dpi(TOP_BAR_HEIGHT_96, self.dpi);
        let btn_w = scale_for_dpi(46, self.dpi);
        if local_y < 0 || local_y >= cap_h {
            return None;
        }
        let x_from_right = self.width_px - local_x;
        if x_from_right < 0 || x_from_right >= btn_w * 4 {
            return None;
        }
        match x_from_right / btn_w {
            0 => Some(CaptionBtn::Close),
            1 => Some(CaptionBtn::Maximize),
            2 => Some(CaptionBtn::Minimize),
            3 => Some(CaptionBtn::GroupMenu),
            _ => None,
        }
    }

    fn btn_anchor_screen(&self, btn: CaptionBtn) -> (i32, i32) {
        unsafe {
            let mut cr = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut cr);
            let mut tr = POINT {
                x: cr.right,
                y: cr.top,
            };
            let _ = ClientToScreen(self.hwnd, &mut tr);
            let btn_w = scale_for_dpi(46, self.dpi);
            let cap_h = scale_for_dpi(TOP_BAR_HEIGHT_96, self.dpi);
            let idx_from_right = match btn {
                CaptionBtn::Close => 1,
                CaptionBtn::Maximize => 2,
                CaptionBtn::Minimize => 3,
                CaptionBtn::GroupMenu => 4,
            };
            (tr.x - idx_from_right * btn_w, tr.y + cap_h)
        }
    }

    fn render(&self) {
        let dpi = self.dpi as f32;
        let clear = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        let _ = self.surface.draw(dpi, clear, |dc, w, h| unsafe {
            let cap_h = (TOP_BAR_HEIGHT_96 as f32).min(h);
            if let Ok(cap_b) = make_brush(dc, self.theme.frame_caption_bg) {
                dc.FillRectangle(&d2d_rect(0.0, 0.0, w, cap_h), &cap_b);
            }
            if let Ok(sep_b) = make_brush(dc, self.theme.frame_border) {
                dc.DrawRectangle(&d2d_rect(0.5, 0.5, w - 0.5, h - 0.5), &sep_b, 1.0, None);
                dc.FillRectangle(&d2d_rect(0.0, cap_h - 1.0, w, cap_h), &sep_b);
            }

            let title_right = (w - 46.0 * 4.0 - 12.0).max(40.0);
            if let Ok(txt_b) = make_brush(dc, self.theme.text_primary) {
                draw_text_str(
                    dc,
                    &self.title,
                    &self.title_fmt,
                    d2d_rect(14.0, 0.0, title_right, cap_h),
                    &txt_b,
                );
            }

            let buttons = [
                (CaptionBtn::GroupMenu, "\u{E8A9}"),
                (CaptionBtn::Minimize, "\u{E921}"),
                (
                    CaptionBtn::Maximize,
                    if self.is_maximized { "\u{E923}" } else { "\u{E922}" },
                ),
                (CaptionBtn::Close, "\u{E8BB}"),
            ];
            for (i, (btn, glyph)) in buttons.iter().enumerate() {
                let bx = w - (4 - i) as f32 * 46.0;
                let br = d2d_rect(bx, 0.0, bx + 46.0, cap_h - 1.0);
                let is_hovered = self.hovered_btn == Some(*btn);
                if is_hovered {
                    let bg = if *btn == CaptionBtn::Close {
                        self.theme.close_hover_bg
                    } else if *btn == CaptionBtn::GroupMenu {
                        self.theme.accent_fill_subtle
                    } else {
                        self.theme.button_hover_bg
                    };
                    if let Ok(hb) = make_brush(dc, bg) {
                        dc.FillRectangle(&br, &hb);
                    }
                } else if *btn == CaptionBtn::GroupMenu {
                    let mut pill = self.theme.accent;
                    pill.a = 0.80;
                    if let Ok(pb) = make_brush(dc, pill) {
                        dc.FillRoundedRectangle(
                            &d2d_rrect(bx + 17.0, cap_h - 5.0, bx + 29.0, cap_h - 3.0, 1.0),
                            &pb,
                        );
                    }
                }

                let fg = if is_hovered && *btn == CaptionBtn::Close {
                    D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 1.0,
                    }
                } else if *btn == CaptionBtn::GroupMenu {
                    self.theme.accent_hover
                } else {
                    self.theme.text_primary
                };
                if let Ok(fg_b) = make_brush(dc, fg) {
                    draw_text_str(dc, glyph, &self.icon_fmt, br, &fg_b);
                }
            }
        });
    }

}

unsafe extern "system" fn frame_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FrameInner;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let inner = &mut *ptr;

    match msg {
        WM_NCCALCSIZE => {
            if wparam.0 != 0 {
                if IsZoomed(hwnd).as_bool() {
                    let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
                    let pad_x = GetSystemMetricsForDpi(SM_CXSIZEFRAME, inner.dpi)
                        + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, inner.dpi);
                    let pad_y = GetSystemMetricsForDpi(SM_CYSIZEFRAME, inner.dpi)
                        + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, inner.dpi);
                    params.rgrc[0].left += pad_x;
                    params.rgrc[0].top += pad_y;
                    params.rgrc[0].right -= pad_x;
                    params.rgrc[0].bottom -= pad_y;
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
            mmi.ptMinTrackSize.x = inner.min_frame_w.max(260);
            mmi.ptMinTrackSize.y = inner.min_frame_h.max(180);
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let mut pt = POINT {
                x: (lparam.0 & 0xFFFF) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            };
            let _ = ScreenToClient(hwnd, &mut pt);
            let lx = pt.x;
            let ly = pt.y;
            let w = inner.width_px.max(1);
            let h = inner.height_px.max(1);

            if !IsZoomed(hwnd).as_bool() {
                let side_border = scale_for_dpi(5, inner.dpi);
                let top_border = scale_for_dpi(4, inner.dpi);
                let corner = scale_for_dpi(9, inner.dpi);

                let on_left = lx < side_border;
                let on_right = lx >= w - side_border;
                let on_top = ly < top_border;
                let on_bottom = ly >= h - side_border;

                if on_top && lx < corner {
                    return LRESULT(HTTOPLEFT as isize);
                }
                if on_top && lx >= w - corner {
                    return LRESULT(HTTOPRIGHT as isize);
                }
                if on_bottom && lx < corner {
                    return LRESULT(HTBOTTOMLEFT as isize);
                }
                if on_bottom && lx >= w - corner {
                    return LRESULT(HTBOTTOMRIGHT as isize);
                }
                if on_left {
                    return LRESULT(HTLEFT as isize);
                }
                if on_right {
                    return LRESULT(HTRIGHT as isize);
                }
                if on_top {
                    return LRESULT(HTTOP as isize);
                }
                if on_bottom {
                    return LRESULT(HTBOTTOM as isize);
                }
            }

            if let Some(btn) = inner.hit_test_caption_btn(lx, ly) {
                return LRESULT(if btn == CaptionBtn::Maximize {
                    HTMAXBUTTON as isize
                } else {
                    HTCLIENT as isize
                });
            }

            let cap_h = scale_for_dpi(TOP_BAR_HEIGHT_96, inner.dpi);
            if ly >= 0 && ly < cap_h {
                return LRESULT(HTCAPTION as isize);
            }

            LRESULT(HTCLIENT as isize)
        }
        WM_SETCURSOR => {
            let hit = (lparam.0 & 0xFFFF) as u32;
            if hit == HTCLIENT || hit == HTCAPTION || hit == HTMAXBUTTON {
                if let Ok(c) = LoadCursorW(None, IDC_ARROW) {
                    SetCursor(Some(c));
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_NCMOUSEMOVE => {
            if wparam.0 as u32 == HTMAXBUTTON {
                if !inner.tracking_nc_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE | TME_NONCLIENT,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    inner.tracking_nc_mouse = true;
                }
                if inner.hovered_btn != Some(CaptionBtn::Maximize) {
                    inner.hovered_btn = Some(CaptionBtn::Maximize);
                    inner.render();
                }
            } else if inner.hovered_btn == Some(CaptionBtn::Maximize) {
                inner.hovered_btn = None;
                inner.render();
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_NCMOUSELEAVE => {
            inner.tracking_nc_mouse = false;
            inner.max_btn_pressed = false;
            if inner.hovered_btn == Some(CaptionBtn::Maximize) {
                inner.hovered_btn = None;
                inner.render();
            }
            LRESULT(0)
        }
        WM_NCLBUTTONDOWN => {
            let hit = wparam.0 as u32;
            if hit == HTMAXBUTTON {
                inner.max_btn_pressed = true;
                return LRESULT(0);
            }
            if hit == HTCAPTION || (hit >= HTLEFT && hit <= HTBOTTOMRIGHT) {
                let ctrl = CONTROLLER_HWND.with(|c| *c.borrow());
                if !ctrl.0.is_null() {
                    let _ = SendMessageW(
                        ctrl,
                        WM_KERKENEZ_RESTACK,
                        Some(WPARAM(inner.group_id as usize)),
                        Some(LPARAM(0)),
                    );
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_NCLBUTTONUP => {
            if wparam.0 as u32 == HTMAXBUTTON && inner.max_btn_pressed {
                inner.max_btn_pressed = false;
                let cmd = if IsZoomed(hwnd).as_bool() {
                    SW_RESTORE
                } else {
                    SW_MAXIMIZE
                };
                let _ = ShowWindow(hwnd, cmd);
                return LRESULT(0);
            }
            inner.max_btn_pressed = false;
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            let lx = (lparam.0 & 0xFFFF) as i16 as i32;
            let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if !inner.tracking_mouse {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
                inner.tracking_mouse = true;
            }
            let next = inner
                .hit_test_caption_btn(lx, ly)
                .filter(|&b| b != CaptionBtn::Maximize);
            if next != inner.hovered_btn {
                inner.hovered_btn = next;
                inner.render();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            inner.tracking_mouse = false;
            if inner.hovered_btn.is_some() {
                inner.hovered_btn = None;
                inner.render();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let lx = (lparam.0 & 0xFFFF) as i16 as i32;
            let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if let Some(btn) = inner.hit_test_caption_btn(lx, ly) {
                let shift_down = (GetKeyState(VK_SHIFT.0 as i32) & (0x8000u16 as i16)) != 0;
                match btn {
                    CaptionBtn::GroupMenu => {
                        if shift_down {
                            push_ui_event(UiEvent::UnfuseGroup {
                                group_id: inner.group_id,
                            });
                        } else {
                            let (ax, ay) = inner.btn_anchor_screen(CaptionBtn::GroupMenu);
                            push_ui_event(UiEvent::OpenGroupMenu {
                                group_id: inner.group_id,
                                anchor_x: ax,
                                anchor_y: ay,
                            });
                        }
                    }
                    CaptionBtn::Minimize => {
                        let _ = ShowWindow(hwnd, SW_MINIMIZE);
                    }
                    CaptionBtn::Maximize => {}
                    CaptionBtn::Close => {
                        push_ui_event(UiEvent::CloseGroup {
                            group_id: inner.group_id,
                        });
                    }
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MBUTTONDOWN => {
            let lx = (lparam.0 & 0xFFFF) as i16 as i32;
            let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if inner.hit_test_caption_btn(lx, ly) == Some(CaptionBtn::GroupMenu) {
                push_ui_event(UiEvent::UnfuseGroup {
                    group_id: inner.group_id,
                });
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SIZING => {
            let edge = wparam.0 as u32;
            let rect = &mut *(lparam.0 as *mut RECT);
            let min_w = inner.min_frame_w.max(260);
            let min_h = inner.min_frame_h.max(180);

            let mut ox = 0i32;
            let mut oy = 0i32;
            let mut pt = POINT::default();
            let have_pt = GetCursorPos(&mut pt).is_ok();

            if rect.right - rect.left <= min_w {
                match edge {
                    WMSZ_LEFT | WMSZ_TOPLEFT | WMSZ_BOTTOMLEFT => {
                        rect.left = rect.right - min_w;
                        if have_pt && pt.x > rect.left {
                            ox = (pt.x - rect.left - 6).max(0);
                        }
                    }
                    WMSZ_RIGHT | WMSZ_TOPRIGHT | WMSZ_BOTTOMRIGHT => {
                        rect.right = rect.left + min_w;
                        if have_pt && pt.x < rect.right {
                            ox = (rect.right - pt.x - 6).max(0);
                        }
                    }
                    _ => {
                        rect.right = rect.left + min_w;
                    }
                }
            }
            if rect.bottom - rect.top <= min_h {
                match edge {
                    WMSZ_TOP | WMSZ_TOPLEFT | WMSZ_TOPRIGHT => {
                        rect.top = rect.bottom - min_h;
                        if have_pt && pt.y > rect.top {
                            oy = (pt.y - rect.top - 6).max(0);
                        }
                    }
                    WMSZ_BOTTOM | WMSZ_BOTTOMLEFT | WMSZ_BOTTOMRIGHT => {
                        rect.bottom = rect.top + min_h;
                        if have_pt && pt.y < rect.bottom {
                            oy = (rect.bottom - pt.y - 6).max(0);
                        }
                    }
                    _ => {
                        rect.bottom = rect.top + min_h;
                    }
                }
            }

            if ox != inner.last_pressure_x || oy != inner.last_pressure_y {
                inner.last_pressure_x = ox;
                inner.last_pressure_y = oy;
                push_ui_event(UiEvent::ResizeLimitPressure {
                    group_id: inner.group_id,
                    overshoot_x: ox,
                    overshoot_y: oy,
                });
            }
            LRESULT(1)
        }
        WM_ENTERSIZEMOVE => {
            if !is_restacking() {
                let ctrl = CONTROLLER_HWND.with(|c| *c.borrow());
                if !ctrl.0.is_null() {
                    let _ = SendMessageW(
                        ctrl,
                        WM_KERKENEZ_RESTACK,
                        Some(WPARAM(inner.group_id as usize)),
                        Some(LPARAM(0)),
                    );
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_EXITSIZEMOVE => {
            if inner.last_pressure_x != 0 || inner.last_pressure_y != 0 {
                inner.last_pressure_x = 0;
                inner.last_pressure_y = 0;
                push_ui_event(UiEvent::ResizeLimitPressure {
                    group_id: inner.group_id,
                    overshoot_x: 0,
                    overshoot_y: 0,
                });
            }
            push_ui_event(UiEvent::FrameSizeMoveEnded {
                group_id: inner.group_id,
            });
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_WINDOWPOSCHANGED => {
            let wp_flags = if lparam.0 != 0 {
                (*(lparam.0 as *const WINDOWPOS)).flags
            } else {
                Default::default()
            };
            // Let DefWindowProc dispatch WM_SIZE first so minimize/maximize state is up-to-date.
            let res = DefWindowProcW(hwnd, msg, wparam, lparam);

            if !IsIconic(hwnd).as_bool() && !inner.is_minimized {
                if (wp_flags & (SWP_NOMOVE | SWP_NOSIZE)) != (SWP_NOMOVE | SWP_NOSIZE) {
                    let mut cr = RECT::default();
                    let mut size_changed = false;
                    if GetClientRect(hwnd, &mut cr).is_ok() {
                        let w = (cr.right - cr.left).max(1);
                        let h = (cr.bottom - cr.top).max(1);
                        let cap_h_px = scale_for_dpi(TOP_BAR_HEIGHT_96, inner.dpi);
                        if w != inner.width_px || h != inner.height_px {
                            size_changed = true;
                            let surface_changed =
                                w != inner.width_px || cap_h_px != inner.surface_h_px;
                            inner.width_px = w;
                            inner.height_px = h;
                            if surface_changed {
                                inner.surface_h_px = cap_h_px;
                                let _ = inner.surface.resize(w as u32, cap_h_px as u32);
                                inner.render();
                            }
                        }
                    }
                    let ctrl = CONTROLLER_HWND.with(|c| *c.borrow());
                    if !ctrl.0.is_null() {
                        let _ = SendMessageW(
                            ctrl,
                            WM_KERKENEZ_FRAME_SYNC,
                            Some(WPARAM(inner.group_id as usize)),
                            Some(LPARAM(if size_changed { 1 } else { 0 })),
                        );
                    } else {
                        push_ui_event(UiEvent::FrameBoundsChanged {
                            group_id: inner.group_id,
                        });
                    }
                }

                if (wp_flags & SWP_NOZORDER) == Default::default()
                    && !is_restacking()
                    && GetForegroundWindow() == hwnd
                {
                    let ctrl = CONTROLLER_HWND.with(|c| *c.borrow());
                    if !ctrl.0.is_null() {
                        let _ = SendMessageW(
                            ctrl,
                            WM_KERKENEZ_RESTACK,
                            Some(WPARAM(inner.group_id as usize)),
                            Some(LPARAM(0)),
                        );
                    }
                }
            }
            res
        }
        WM_SIZE => {
            let kind = wparam.0 as u32;
            let now_max = kind == SIZE_MAXIMIZED;
            if kind == SIZE_MINIMIZED {
                inner.is_minimized = true;
                push_ui_event(UiEvent::FrameMinimized {
                    group_id: inner.group_id,
                });
            } else if kind == SIZE_RESTORED || now_max {
                let was_min = inner.is_minimized;
                inner.is_minimized = false;
                if inner.is_maximized != now_max {
                    inner.is_maximized = now_max;
                    inner.render();
                }
                if was_min {
                    push_ui_event(UiEvent::FrameRestored {
                        group_id: inner.group_id,
                    });
                }
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let res = DefWindowProcW(hwnd, msg, wparam, lparam);
            if (wparam.0 & 0xFFFF) != 0 && !is_restacking() {
                let ctrl = CONTROLLER_HWND.with(|c| *c.borrow());
                if !ctrl.0.is_null() {
                    let _ = SendMessageW(
                        ctrl,
                        WM_KERKENEZ_RESTACK,
                        Some(WPARAM(inner.group_id as usize)),
                        Some(LPARAM(0)),
                    );
                    let _ = PostMessageW(
                        Some(ctrl),
                        WM_KERKENEZ_RESTACK,
                        WPARAM(inner.group_id as usize),
                        LPARAM(1),
                    );
                } else {
                    push_ui_event(UiEvent::FrameActivated {
                        group_id: inner.group_id,
                    });
                }
            }
            res
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            let suggested = RectI::from(*(lparam.0 as *const RECT));
            inner.dpi = new_dpi.max(96);
            let cap_h_px = scale_for_dpi(TOP_BAR_HEIGHT_96, inner.dpi);
            if cap_h_px != inner.surface_h_px {
                inner.surface_h_px = cap_h_px;
                let _ = inner
                    .surface
                    .resize(inner.width_px.max(1) as u32, cap_h_px.max(1) as u32);
            }
            inner.render();
            push_ui_event(UiEvent::FrameDpiChanged {
                group_id: inner.group_id,
                suggested,
            });
            LRESULT(0)
        }
        WM_CLOSE => {
            push_ui_event(UiEvent::CloseGroup {
                group_id: inner.group_id,
            });
            LRESULT(0)
        }
        WM_PAINT => {
            let _ = DefWindowProcW(hwnd, msg, wparam, lparam);
            inner.render();
            LRESULT(0)
        }
        WM_DESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------------------------------------------------------------------------
// Interactive Splitter Strip Windows (between panes)
// ---------------------------------------------------------------------------

struct SplitterInner {
    group_id: u64,
    split_id: usize,
    axis: SplitAxis,
    hwnd: HWND,
    surface: DCompSurface,
    theme: ThemeColors,
    dpi: u32,
    width_px: i32,
    height_px: i32,
    hovered: bool,
    dragging: bool,
    tracking: bool,
}

pub struct SplitterStripWindow {
    inner: Box<SplitterInner>,
}

impl SplitterStripWindow {
    pub fn new(
        ctx: Rc<DCompContext>,
        group_id: u64,
        split_id: usize,
        axis: SplitAxis,
        rect: RectI,
        dpi: u32,
        theme: ThemeColors,
    ) -> windows::core::Result<Self> {
        ensure_frame_classes();
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let cls_w: Vec<u16> = SPLITTER_CLASS.encode_utf16().chain(Some(0)).collect();
            let empty: Vec<u16> = vec![0];
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                PCWSTR(cls_w.as_ptr()),
                PCWSTR(empty.as_ptr()),
                WS_POPUP,
                rect.left,
                rect.top,
                rect.width().max(4),
                rect.height().max(4),
                None,
                None,
                Some(hinst),
                None,
            )?;

            let surface = DCompSurface::new(
                ctx,
                hwnd,
                rect.width().max(4) as u32,
                rect.height().max(4) as u32,
            )?;
            let mut inner = Box::new(SplitterInner {
                group_id,
                split_id,
                axis,
                hwnd,
                surface,
                theme,
                dpi: dpi.max(96),
                width_px: rect.width().max(4),
                height_px: rect.height().max(4),
                hovered: false,
                dragging: false,
                tracking: false,
            });
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                (&mut *inner as *mut SplitterInner) as isize,
            );
            inner.render();
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            Ok(Self { inner })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.inner.hwnd
    }

    pub fn split_id(&self) -> usize {
        self.inner.split_id
    }

    pub fn axis(&self) -> SplitAxis {
        self.inner.axis
    }

    pub fn update(&mut self, rect: RectI, dpi: u32, theme: ThemeColors) {
        let eff_dpi = dpi.max(96);
        let w = rect.width().max(4);
        let h = rect.height().max(4);
        let needs_redraw = w != self.inner.width_px
            || h != self.inner.height_px
            || eff_dpi != self.inner.dpi
            || theme.dark_mode != self.inner.theme.dark_mode
            || (theme.accent.r - self.inner.theme.accent.r).abs() > 0.01;
        self.inner.dpi = eff_dpi;
        self.inner.theme = theme;
        self.inner.width_px = w;
        self.inner.height_px = h;
        unsafe {
            let flags = if needs_redraw {
                SWP_NOACTIVATE | SWP_NOZORDER
            } else {
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER
            };
            let _ = SetWindowPos(
                self.inner.hwnd,
                None,
                rect.left,
                rect.top,
                w,
                h,
                flags,
            );
        }
        if needs_redraw {
            let _ = self.inner.surface.resize(w as u32, h as u32);
            self.inner.render();
        }
    }
}

impl Drop for SplitterStripWindow {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.inner.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.inner.hwnd);
        }
    }
}

impl SplitterInner {
    fn render(&self) {
        let dpi = self.dpi as f32;
        let clear = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        let _ = self.surface.draw(dpi, clear, |dc, w, h| unsafe {
            let line_col = if self.dragging {
                self.theme.accent
            } else if self.hovered {
                self.theme.accent_hover
            } else {
                self.theme.frame_border
            };
            if let Ok(lb) = make_brush(dc, line_col) {
                match self.axis {
                    SplitAxis::Vertical => {
                        let cx = w * 0.5;
                        dc.FillRectangle(&d2d_rect(cx - 0.5, 0.0, cx + 0.5, h), &lb);
                        if self.hovered || self.dragging {
                            let pill_h = (h * 0.25).clamp(18.0, 44.0);
                            let py = (h - pill_h) * 0.5;
                            dc.FillRoundedRectangle(
                                &d2d_rrect(cx - 1.5, py, cx + 1.5, py + pill_h, 1.5),
                                &lb,
                            );
                        }
                    }
                    SplitAxis::Horizontal => {
                        let cy = h * 0.5;
                        dc.FillRectangle(&d2d_rect(0.0, cy - 0.5, w, cy + 0.5), &lb);
                        if self.hovered || self.dragging {
                            let pill_w = (w * 0.25).clamp(18.0, 44.0);
                            let px = (w - pill_w) * 0.5;
                            dc.FillRoundedRectangle(
                                &d2d_rrect(px, cy - 1.5, px + pill_w, cy + 1.5, 1.5),
                                &lb,
                            );
                        }
                    }
                }
            }
        });
    }
}

unsafe extern "system" fn splitter_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SplitterInner;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let inner = &mut *ptr;

    match msg {
        WM_SETCURSOR => {
            let cursor_id = match inner.axis {
                SplitAxis::Vertical => IDC_SIZEWE,
                SplitAxis::Horizontal => IDC_SIZENS,
            };
            if let Ok(c) = LoadCursorW(None, cursor_id) {
                SetCursor(Some(c));
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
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
            if !inner.hovered {
                inner.hovered = true;
                inner.render();
            }
            if inner.dragging {
                let ctrl = CONTROLLER_HWND.with(|c| *c.borrow());
                if !ctrl.0.is_null() {
                    let _ = SendMessageW(
                        ctrl,
                        WM_KERKENEZ_SPLITTER_DRAG,
                        Some(WPARAM(inner.group_id as usize)),
                        Some(LPARAM(inner.split_id as isize)),
                    );
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            inner.tracking = false;
            if inner.hovered && !inner.dragging {
                inner.hovered = false;
                inner.render();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            inner.dragging = true;
            SetCapture(hwnd);
            inner.render();
            if !is_restacking() {
                let ctrl = CONTROLLER_HWND.with(|c| *c.borrow());
                if !ctrl.0.is_null() {
                    let _ = SendMessageW(
                        ctrl,
                        WM_KERKENEZ_RESTACK,
                        Some(WPARAM(inner.group_id as usize)),
                        Some(LPARAM(0)),
                    );
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if inner.dragging {
                inner.dragging = false;
                let _ = ReleaseCapture();
                inner.render();
                push_ui_event(UiEvent::SplitterDragEnd {
                    group_id: inner.group_id,
                });
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if inner.dragging {
                inner.dragging = false;
                inner.render();
                push_ui_event(UiEvent::SplitterDragEnd {
                    group_id: inner.group_id,
                });
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------------------------------------------------------------------------
// Invisible Outer-Edge Resize Strips (catch clicks above member DWM borders)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeEdgeSide {
    Left,
    Right,
    Bottom,
}

struct EdgeInner {
    frame_hwnd: HWND,
    hwnd: HWND,
    side: ResizeEdgeSide,
    dpi: u32,
    visible: bool,
}

pub struct ResizeEdgeWindow {
    inner: Box<EdgeInner>,
}

impl ResizeEdgeWindow {
    pub fn new(frame_hwnd: HWND, side: ResizeEdgeSide, dpi: u32) -> windows::core::Result<Self> {
        ensure_frame_classes();
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let cls_w: Vec<u16> = EDGE_CLASS.encode_utf16().chain(Some(0)).collect();
            let empty: Vec<u16> = vec![0];
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                PCWSTR(cls_w.as_ptr()),
                PCWSTR(empty.as_ptr()),
                WS_POPUP,
                0,
                0,
                4,
                4,
                None,
                None,
                Some(hinst),
                None,
            )?;
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA);
            let mut inner = Box::new(EdgeInner {
                frame_hwnd,
                hwnd,
                side,
                dpi: dpi.max(96),
                visible: false,
            });
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                (&mut *inner as *mut EdgeInner) as isize,
            );
            Ok(Self { inner })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.inner.hwnd
    }

    pub fn side(&self) -> ResizeEdgeSide {
        self.inner.side
    }

    pub fn update(&mut self, rect: RectI, dpi: u32, visible: bool) {
        self.inner.dpi = dpi.max(96);
        self.inner.visible = visible;
        unsafe {
            if !visible {
                let _ = ShowWindow(self.inner.hwnd, SW_HIDE);
            } else {
                let _ = SetWindowPos(
                    self.inner.hwnd,
                    None,
                    rect.left,
                    rect.top,
                    rect.width().max(4),
                    rect.height().max(4),
                    SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW,
                );
            }
        }
    }
}

impl Drop for ResizeEdgeWindow {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.inner.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.inner.hwnd);
        }
    }
}

impl EdgeInner {
    fn edge_hit_and_wmsz(&self) -> (u32, u32) {
        unsafe {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mut cr = RECT::default();
            let _ = GetClientRect(self.frame_hwnd, &mut cr);
            let mut tl = POINT {
                x: cr.left,
                y: cr.top,
            };
            let mut br = POINT {
                x: cr.right,
                y: cr.bottom,
            };
            let _ = ClientToScreen(self.frame_hwnd, &mut tl);
            let _ = ClientToScreen(self.frame_hwnd, &mut br);
            let corner = scale_for_dpi(14, self.dpi);
            match self.side {
                ResizeEdgeSide::Left => {
                    if pt.y >= br.y - corner {
                        (HTBOTTOMLEFT, WMSZ_BOTTOMLEFT)
                    } else {
                        (HTLEFT, WMSZ_LEFT)
                    }
                }
                ResizeEdgeSide::Right => {
                    if pt.y >= br.y - corner {
                        (HTBOTTOMRIGHT, WMSZ_BOTTOMRIGHT)
                    } else {
                        (HTRIGHT, WMSZ_RIGHT)
                    }
                }
                ResizeEdgeSide::Bottom => {
                    if pt.x < tl.x + corner {
                        (HTBOTTOMLEFT, WMSZ_BOTTOMLEFT)
                    } else if pt.x >= br.x - corner {
                        (HTBOTTOMRIGHT, WMSZ_BOTTOMRIGHT)
                    } else {
                        (HTBOTTOM, WMSZ_BOTTOM)
                    }
                }
            }
        }
    }
}

unsafe extern "system" fn edge_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut EdgeInner;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let inner = &mut *ptr;

    match msg {
        WM_SETCURSOR => {
            let (hit, _) = inner.edge_hit_and_wmsz();
            let cursor_id = match hit {
                HTLEFT | HTRIGHT => IDC_SIZEWE,
                HTBOTTOM => IDC_SIZENS,
                HTBOTTOMLEFT => IDC_SIZENESW,
                HTBOTTOMRIGHT => IDC_SIZENWSE,
                _ => IDC_ARROW,
            };
            if let Ok(c) = LoadCursorW(None, cursor_id) {
                SetCursor(Some(c));
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let _ = ReleaseCapture();
            let (_, wmsz) = inner.edge_hit_and_wmsz();
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let lp = ((pt.y & 0xFFFF) << 16) | (pt.x & 0xFFFF);
            let _ = PostMessageW(
                Some(inner.frame_hwnd),
                WM_SYSCOMMAND,
                WPARAM((SC_SIZE + wmsz) as usize),
                LPARAM(lp as isize),
            );
            LRESULT(0)
        }
        WM_DESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------------------------------------------------------------------------
// Native Fluent Acrylic Menu Popup for the 4th Caption Button
// ---------------------------------------------------------------------------

fn clamp_popup_to_work_area(
    desired_left: i32,
    desired_top: i32,
    w_px: i32,
    h_px: i32,
    anchor: POINT,
) -> (i32, i32) {
    unsafe {
        let hmon = MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let wa = mi.rcWork;
            let l = desired_left.clamp(wa.left + 4, (wa.right - w_px - 4).max(wa.left + 4));
            let t = desired_top.clamp(wa.top + 4, (wa.bottom - h_px - 4).max(wa.top + 4));
            return (l, t);
        }
    }
    (desired_left, desired_top)
}

struct MenuItem {
    label: String,
    shortcut: String,
    action: GroupMenuAction,
    checked: bool,
}

struct MenuInner {
    group_id: u64,
    hwnd: HWND,
    surface: DCompSurface,
    text_fmt: IDWriteTextFormat,
    hint_fmt: IDWriteTextFormat,
    theme: ThemeColors,
    dpi: u32,
    items: Vec<MenuItem>,
    hovered_idx: Option<usize>,
    tracking: bool,
}

pub struct GroupMenuPopup {
    inner: Box<MenuInner>,
}

impl GroupMenuPopup {
    pub fn show(
        ctx: Rc<DCompContext>,
        group_id: u64,
        anchor_x: i32,
        anchor_y: i32,
        dpi: u32,
        theme: ThemeColors,
        always_on_top: bool,
    ) -> windows::core::Result<Self> {
        ensure_frame_classes();
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let cls_w: Vec<u16> = MENU_CLASS.encode_utf16().chain(Some(0)).collect();
            let empty: Vec<u16> = vec![0];

            let items = vec![
                MenuItem {
                    label: "Change Layout...".into(),
                    shortcut: "\u{25B8}".into(),
                    action: GroupMenuAction::OpenLayoutPicker,
                    checked: false,
                },
                MenuItem {
                    label: "Save Workspace...".into(),
                    shortcut: ".kwindow".into(),
                    action: GroupMenuAction::SaveWorkspace,
                    checked: false,
                },
                MenuItem {
                    label: "Swap Panes".into(),
                    shortcut: "".into(),
                    action: GroupMenuAction::SwapPanes,
                    checked: false,
                },
                MenuItem {
                    label: "Replace Active Pane".into(),
                    shortcut: "".into(),
                    action: GroupMenuAction::ReplaceActivePane,
                    checked: false,
                },
                MenuItem {
                    label: "Detach Active Pane".into(),
                    shortcut: "".into(),
                    action: GroupMenuAction::DetachActivePane,
                    checked: false,
                },
                MenuItem {
                    label: "Always on Top".into(),
                    shortcut: if always_on_top { "\u{2713}".into() } else { "".into() },
                    action: GroupMenuAction::ToggleAlwaysOnTop,
                    checked: always_on_top,
                },
                MenuItem {
                    label: "Unfuse Group".into(),
                    shortcut: "Shift+Click".into(),
                    action: GroupMenuAction::UnfuseGroup,
                    checked: false,
                },
                MenuItem {
                    label: "Close All Panes".into(),
                    shortcut: "Alt+F4".into(),
                    action: GroupMenuAction::CloseAllPanes,
                    checked: false,
                },
            ];

            let eff_dpi = dpi.max(96);
            let w_px = scale_for_dpi(248, eff_dpi);
            let h_px = scale_for_dpi(12 + (items.len() as i32) * 34, eff_dpi);
            let (left, top) = clamp_popup_to_work_area(
                anchor_x - w_px + scale_for_dpi(46, eff_dpi),
                anchor_y + scale_for_dpi(2, eff_dpi),
                w_px,
                h_px,
                POINT {
                    x: anchor_x,
                    y: anchor_y,
                },
            );

            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                PCWSTR(cls_w.as_ptr()),
                PCWSTR(empty.as_ptr()),
                WS_POPUP,
                left,
                top,
                w_px,
                h_px,
                None,
                None,
                Some(hinst),
                None,
            )?;

            apply_dwm_dark_mode(hwnd, theme.dark_mode);
            apply_dwm_backdrop(hwnd, DWMSBT_TRANSIENTWINDOW);
            apply_dwm_corners(hwnd, DWMWCP_ROUND);

            let surface = DCompSurface::new(ctx.clone(), hwnd, w_px as u32, h_px as u32)?;
            let text_fmt = ctx.create_text_format("Segoe UI Variable Text", 13.0, false, false)?;
            let hint_fmt = ctx.create_text_format("Segoe UI Variable Text", 11.0, false, false)?;
            let _ = hint_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING);

            let mut inner = Box::new(MenuInner {
                group_id,
                hwnd,
                surface,
                text_fmt,
                hint_fmt,
                theme,
                dpi: eff_dpi,
                items,
                hovered_idx: None,
                tracking: false,
            });
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                (&mut *inner as *mut MenuInner) as isize,
            );
            inner.render();
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                left,
                top,
                w_px,
                h_px,
                SWP_SHOWWINDOW,
            );
            let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd);
            Ok(Self { inner })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.inner.hwnd
    }
}

impl Drop for GroupMenuPopup {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.inner.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.inner.hwnd);
        }
    }
}

impl MenuInner {
    fn hit_idx(&self, local_y: i32) -> Option<usize> {
        let pad = scale_for_dpi(6, self.dpi);
        let row_h = scale_for_dpi(34, self.dpi);
        if local_y < pad {
            return None;
        }
        let idx = ((local_y - pad) / row_h) as usize;
        if idx < self.items.len() {
            Some(idx)
        } else {
            None
        }
    }

    fn render(&self) {
        let dpi = self.dpi as f32;
        let clear = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        let _ = self.surface.draw(dpi, clear, |dc, w, h| unsafe {
            if let Ok(bg) = make_brush(dc, self.theme.bar_surface) {
                dc.FillRoundedRectangle(&d2d_rrect(0.5, 0.5, w - 0.5, h - 0.5, 8.0), &bg);
            }
            if let Ok(br) = make_brush(dc, self.theme.bar_border) {
                dc.DrawRoundedRectangle(&d2d_rrect(0.5, 0.5, w - 0.5, h - 0.5, 8.0), &br, 1.0, None);
            }
            let txt_b = make_brush(dc, self.theme.text_primary).ok();
            let hint_b = make_brush(dc, self.theme.text_secondary).ok();
            let hover_b = make_brush(dc, self.theme.button_hover_bg).ok();

            for (i, item) in self.items.iter().enumerate() {
                let y = 6.0 + (i as f32) * 34.0;
                if self.hovered_idx == Some(i) {
                    if let Some(ref hb) = hover_b {
                        dc.FillRoundedRectangle(
                            &d2d_rrect(5.0, y + 1.0, w - 5.0, y + 33.0, 5.0),
                            hb,
                        );
                    }
                }
                if let Some(ref tb) = txt_b {
                    draw_text_str(
                        dc,
                        &item.label,
                        &self.text_fmt,
                        d2d_rect(14.0, y, w - 68.0, y + 34.0),
                        tb,
                    );
                }
                if !item.shortcut.is_empty() {
                    let b_opt = if item.checked { txt_b.as_ref() } else { hint_b.as_ref() };
                    if let Some(hb) = b_opt {
                        draw_text_str(
                            dc,
                            &item.shortcut,
                            &self.hint_fmt,
                            d2d_rect(w - 86.0, y, w - 12.0, y + 34.0),
                            hb,
                        );
                    }
                }
            }
        });
    }
}

unsafe extern "system" fn menu_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut MenuInner;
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
            let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let next = inner.hit_idx(ly);
            if next != inner.hovered_idx {
                inner.hovered_idx = next;
                inner.render();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            inner.tracking = false;
            if inner.hovered_idx.is_some() {
                inner.hovered_idx = None;
                inner.render();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if let Some(idx) = inner.hit_idx(ly) {
                let action = inner.items[idx].action;
                push_ui_event(UiEvent::MenuAction {
                    group_id: inner.group_id,
                    action,
                });
            }
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_DESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------------------------------------------------------------------------
// Visual Windows 11 Layout Picker Flyout (opened from "Change Layout...")
// ---------------------------------------------------------------------------

struct LayoutCard {
    template: LayoutTemplate,
    card_rect_px: RectI,
}

struct LayoutPickerInner {
    group_id: u64,
    hwnd: HWND,
    surface: DCompSurface,
    header_fmt: IDWriteTextFormat,
    hint_fmt: IDWriteTextFormat,
    theme: ThemeColors,
    dpi: u32,
    cards: Vec<LayoutCard>,
    active_template_id: String,
    hovered_idx: Option<usize>,
    tracking: bool,
}

pub struct LayoutPickerPopup {
    inner: Box<LayoutPickerInner>,
}

impl LayoutPickerPopup {
    pub fn show(
        ctx: Rc<DCompContext>,
        group_id: u64,
        anchor_x: i32,
        anchor_y: i32,
        dpi: u32,
        theme: ThemeColors,
        templates: Vec<LayoutTemplate>,
        active_template_id: &str,
    ) -> windows::core::Result<Self> {
        ensure_frame_classes();
        unsafe {
            let eff_dpi = dpi.max(96);
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let cls_w: Vec<u16> = LAYOUT_PICKER_CLASS.encode_utf16().chain(Some(0)).collect();
            let empty: Vec<u16> = vec![0];

            let count = templates.len().max(1);
            let cols = 3i32;
            let rows = (((count as i32) + cols - 1) / cols).max(1);
            let pad_x = scale_for_dpi(14, eff_dpi);
            let header_h = scale_for_dpi(34, eff_dpi);
            let pad_bot = scale_for_dpi(14, eff_dpi);
            let card_w = scale_for_dpi(84, eff_dpi);
            let card_h = scale_for_dpi(54, eff_dpi);
            let gap = scale_for_dpi(10, eff_dpi);

            let w_px = pad_x * 2 + cols * card_w + (cols - 1) * gap;
            let h_px = header_h + rows * card_h + (rows - 1) * gap + pad_bot;

            let (left, top) = clamp_popup_to_work_area(
                anchor_x - w_px + scale_for_dpi(46, eff_dpi),
                anchor_y + scale_for_dpi(2, eff_dpi),
                w_px,
                h_px,
                POINT {
                    x: anchor_x,
                    y: anchor_y,
                },
            );

            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                PCWSTR(cls_w.as_ptr()),
                PCWSTR(empty.as_ptr()),
                WS_POPUP,
                left,
                top,
                w_px,
                h_px,
                None,
                None,
                Some(hinst),
                None,
            )?;

            apply_dwm_dark_mode(hwnd, theme.dark_mode);
            apply_dwm_backdrop(hwnd, DWMSBT_TRANSIENTWINDOW);
            apply_dwm_corners(hwnd, DWMWCP_ROUND);

            let surface = DCompSurface::new(ctx.clone(), hwnd, w_px as u32, h_px as u32)?;
            let header_fmt = ctx.create_text_format("Segoe UI Variable Text", 12.5, true, false)?;
            let hint_fmt = ctx.create_text_format("Segoe UI Variable Text", 11.5, false, false)?;
            let _ = hint_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING);

            let mut cards = Vec::with_capacity(templates.len());
            for (i, tmpl) in templates.into_iter().enumerate() {
                let c = (i as i32) % cols;
                let r = (i as i32) / cols;
                let cx = pad_x + c * (card_w + gap);
                let cy = header_h + r * (card_h + gap);
                cards.push(LayoutCard {
                    template: tmpl,
                    card_rect_px: RectI::new(cx, cy, cx + card_w, cy + card_h),
                });
            }

            let mut inner = Box::new(LayoutPickerInner {
                group_id,
                hwnd,
                surface,
                header_fmt,
                hint_fmt,
                theme,
                dpi: eff_dpi,
                cards,
                active_template_id: active_template_id.to_string(),
                hovered_idx: None,
                tracking: false,
            });
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                (&mut *inner as *mut LayoutPickerInner) as isize,
            );
            inner.render();
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                left,
                top,
                w_px,
                h_px,
                SWP_SHOWWINDOW,
            );
            let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd);
            Ok(Self { inner })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.inner.hwnd
    }
}

impl Drop for LayoutPickerPopup {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.inner.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.inner.hwnd);
        }
    }
}

impl LayoutPickerInner {
    fn hit_card(&self, lx: i32, ly: i32) -> Option<usize> {
        self.cards.iter().position(|c| c.card_rect_px.contains_pt(lx, ly))
    }

    fn render(&self) {
        let dpi = self.dpi as f32;
        let scale = (dpi / 96.0).max(0.5);
        let clear = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        let _ = self.surface.draw(dpi, clear, |dc, w, h| unsafe {
            if let Ok(bg) = make_brush(dc, self.theme.bar_surface) {
                dc.FillRoundedRectangle(&d2d_rrect(0.5, 0.5, w - 0.5, h - 0.5, 8.0), &bg);
            }
            if let Ok(br) = make_brush(dc, self.theme.bar_border) {
                dc.DrawRoundedRectangle(&d2d_rrect(0.5, 0.5, w - 0.5, h - 0.5, 8.0), &br, 1.0, None);
            }

            if let Ok(tb) = make_brush(dc, self.theme.text_primary) {
                draw_text_str(
                    dc,
                    "Choose a layout",
                    &self.header_fmt,
                    d2d_rect(14.0, 6.0, w * 0.52, 30.0),
                    &tb,
                );
            }

            let preview = self
                .hovered_idx
                .and_then(|idx| self.cards.get(idx))
                .or_else(|| {
                    self.cards
                        .iter()
                        .find(|c| c.template.id == self.active_template_id)
                });
            if let Some(card) = preview {
                let label = format!(
                    "{} \u{00B7} {}",
                    card.template.name,
                    card.template.root.zone_count()
                );
                if let Ok(hb) = make_brush(dc, self.theme.text_secondary) {
                    draw_text_str(
                        dc,
                        &label,
                        &self.hint_fmt,
                        d2d_rect(w * 0.44, 6.0, w - 14.0, 30.0),
                        &hb,
                    );
                }
            }

            let card_bg = make_brush(dc, self.theme.card_surface).ok();
            let card_border = make_brush(dc, self.theme.card_border).ok();
            let active_bg = make_brush(dc, self.theme.accent_fill_subtle).ok();
            let accent_b = make_brush(dc, self.theme.accent).ok();
            let zone_b = make_brush(dc, self.theme.zone_fill).ok();
            let zone_hover_b = make_brush(dc, self.theme.zone_hover_fill).ok();
            let zone_border_b = make_brush(dc, self.theme.zone_border).ok();

            for (i, card) in self.cards.iter().enumerate() {
                let l = card.card_rect_px.left as f32 / scale;
                let t = card.card_rect_px.top as f32 / scale;
                let r = card.card_rect_px.right as f32 / scale;
                let b = card.card_rect_px.bottom as f32 / scale;
                let rr = d2d_rrect(l, t, r, b, 6.0);

                let is_hovered = self.hovered_idx == Some(i);
                let is_active = card.template.id == self.active_template_id;

                if is_hovered || is_active {
                    if let Some(ref ab) = active_bg {
                        dc.FillRoundedRectangle(&rr, ab);
                    }
                    if let Some(ref br) = accent_b {
                        dc.DrawRoundedRectangle(&rr, br, if is_hovered { 1.5 } else { 1.25 }, None);
                    }
                } else {
                    if let Some(ref cb) = card_bg {
                        dc.FillRoundedRectangle(&rr, cb);
                    }
                    if let Some(ref br) = card_border {
                        dc.DrawRoundedRectangle(&rr, br, 1.0, None);
                    }
                }

                let zones = card
                    .template
                    .root
                    .compute_zones(RectF::new(l + 6.0, t + 6.0, r - 6.0, b - 6.0));
                for z in zones {
                    let zr = d2d_rrect(
                        z.rect.left + 1.5,
                        z.rect.top + 1.5,
                        z.rect.right - 1.5,
                        z.rect.bottom - 1.5,
                        2.5,
                    );
                    let fill_opt = if is_hovered {
                        zone_hover_b.as_ref()
                    } else {
                        zone_b.as_ref()
                    };
                    if let Some(fb) = fill_opt {
                        dc.FillRoundedRectangle(&zr, fb);
                    }
                    if !is_hovered {
                        if let Some(ref zb) = zone_border_b {
                            dc.DrawRoundedRectangle(&zr, zb, 1.0, None);
                        }
                    }
                }
            }
        });
    }
}

unsafe extern "system" fn layout_picker_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut LayoutPickerInner;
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
            let lx = (lparam.0 & 0xFFFF) as i16 as i32;
            let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let next = inner.hit_card(lx, ly);
            if next != inner.hovered_idx {
                inner.hovered_idx = next;
                inner.render();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            inner.tracking = false;
            if inner.hovered_idx.is_some() {
                inner.hovered_idx = None;
                inner.render();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let lx = (lparam.0 & 0xFFFF) as i16 as i32;
            let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if let Some(idx) = inner.hit_card(lx, ly) {
                let template_id = inner.cards[idx].template.id.to_string();
                push_ui_event(UiEvent::SelectLayout {
                    group_id: inner.group_id,
                    template_id,
                });
            }
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                let _ = ShowWindow(hwnd, SW_HIDE);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_DESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
