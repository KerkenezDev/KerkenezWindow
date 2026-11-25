use crate::core::geometry::RectI;
use crate::ui::d2d::{d2d_rrect, make_brush, DCompContext, DCompSurface};
use std::cell::RefCell;
use std::rc::Rc;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, KillTimer, RegisterClassExW, SetTimer,
    SetWindowPos, ShowWindow, CS_HREDRAW, CS_VREDRAW, HWND_TOP, SWP_NOACTIVATE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SW_HIDE, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};

pub const LIMIT_BORDER_TIMER_ID: usize = 9104;
const LIMIT_CLASS: &str = "Kerkenez_LimitBorder";

thread_local! {
    static LIMIT_CLASS_INIT: RefCell<bool> = const { RefCell::new(false) };
}

fn ensure_limit_class() {
    LIMIT_CLASS_INIT.with(|init| {
        if *init.borrow() {
            return;
        }
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let cls_w: Vec<u16> = LIMIT_CLASS.encode_utf16().chain(Some(0)).collect();
            let _ = RegisterClassExW(&WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(def_proc),
                hInstance: hinst,
                hbrBackground: HBRUSH::default(),
                lpszClassName: PCWSTR(cls_w.as_ptr()),
                ..Default::default()
            });
        }
        *init.borrow_mut() = true;
    });
}

unsafe extern "system" fn def_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

pub struct LimitBorderOverlay {
    hwnd: HWND,
    surface: DCompSurface,
    group_bounds: RectI,
    constrained_rects: Vec<RectI>,
    dpi: u32,
    visible: bool,
    target_intensity: f32,
    current_intensity: f32,
}

impl LimitBorderOverlay {
    pub fn new(ctx: Rc<DCompContext>) -> windows::core::Result<Self> {
        ensure_limit_class();
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let cls_w: Vec<u16> = LIMIT_CLASS.encode_utf16().chain(Some(0)).collect();
            let empty: Vec<u16> = vec![0];
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOREDIRECTIONBITMAP,
                PCWSTR(cls_w.as_ptr()),
                PCWSTR(empty.as_ptr()),
                WS_POPUP,
                0,
                0,
                320,
                240,
                None,
                None,
                Some(hinst),
                None,
            )?;
            let surface = DCompSurface::new(ctx, hwnd, 320, 240)?;
            Ok(Self {
                hwnd,
                surface,
                group_bounds: RectI::new(0, 0, 320, 240),
                constrained_rects: Vec::new(),
                dpi: 96,
                visible: false,
                target_intensity: 0.0,
                current_intensity: 0.0,
            })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn set_pressure(
        &mut self,
        group_bounds: RectI,
        constrained_rects: Vec<RectI>,
        overshoot_px: i32,
        dpi: u32,
        timer_host: HWND,
    ) {
        self.dpi = dpi.max(96);
        let new_target = if overshoot_px > 0 && !constrained_rects.is_empty() {
            (0.18 + (overshoot_px as f32 / 85.0)).clamp(0.18, 1.0)
        } else {
            0.0
        };
        self.target_intensity = new_target;
        if !constrained_rects.is_empty() {
            self.constrained_rects = constrained_rects;
        }
        self.group_bounds = group_bounds;

        if new_target > 0.0 {
            let w = group_bounds.width().max(1);
            let h = group_bounds.height().max(1);
            let _ = self.surface.resize(w as u32, h as u32);
            if !self.visible {
                self.visible = true;
                self.current_intensity = (self.current_intensity.max(0.15)).min(1.0);
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        Some(HWND_TOP),
                        group_bounds.left,
                        group_bounds.top,
                        w,
                        h,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                }
            } else {
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        group_bounds.left,
                        group_bounds.top,
                        w,
                        h,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    );
                }
            }
            self.render();
            unsafe {
                let _ = SetTimer(Some(timer_host), LIMIT_BORDER_TIMER_ID, 16, None);
            }
        } else if self.visible {
            unsafe {
                let _ = SetTimer(Some(timer_host), LIMIT_BORDER_TIMER_ID, 16, None);
            }
        }
    }

    pub fn clear(&mut self, timer_host: HWND) {
        self.target_intensity = 0.0;
        self.current_intensity = 0.0;
        self.constrained_rects.clear();
        if self.visible {
            self.visible = false;
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
        unsafe {
            let _ = KillTimer(Some(timer_host), LIMIT_BORDER_TIMER_ID);
        }
    }

    pub fn on_timer(&mut self, timer_host: HWND) -> bool {
        if !self.visible {
            unsafe {
                let _ = KillTimer(Some(timer_host), LIMIT_BORDER_TIMER_ID);
            }
            return true;
        }
        let rate = if self.target_intensity > self.current_intensity {
            0.34
        } else {
            0.22
        };
        self.current_intensity += (self.target_intensity - self.current_intensity) * rate;
        if self.target_intensity == 0.0 && self.current_intensity < 0.02 {
            self.clear(timer_host);
            return true;
        }
        if (self.current_intensity - self.target_intensity).abs() < 0.01 {
            self.current_intensity = self.target_intensity;
            self.render();
            if self.target_intensity > 0.0 {
                unsafe {
                    let _ = KillTimer(Some(timer_host), LIMIT_BORDER_TIMER_ID);
                }
            } else {
                self.clear(timer_host);
                return true;
            }
            return false;
        }
        self.render();
        false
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
        let intensity = self.current_intensity.clamp(0.0, 1.0);
        let core_thick = 1.5 + intensity * 4.5; // 1.5 -> 6.0 DIPs
        let halo_thick = core_thick + 3.0;

        let core_col = D2D1_COLOR_F {
            r: 1.0,
            g: 0.23,
            b: 0.28,
            a: (0.45 + 0.52 * intensity).clamp(0.0, 0.97),
        };
        let halo_col = D2D1_COLOR_F {
            r: 0.91,
            g: 0.07,
            b: 0.14,
            a: (0.18 * intensity).clamp(0.0, 0.35),
        };

        let _ = self.surface.draw(dpi, clear, |dc, _w, _h| unsafe {
            let core_b = make_brush(dc, core_col).ok();
            let halo_b = make_brush(dc, halo_col).ok();
            let inset = core_thick * 0.5 + 0.5;

            for r in &self.constrained_rects {
                let l = (r.left - self.group_bounds.left) as f32 / scale + inset;
                let t = (r.top - self.group_bounds.top) as f32 / scale + inset;
                let rr_x = (r.right - self.group_bounds.left) as f32 / scale - inset;
                let b = (r.bottom - self.group_bounds.top) as f32 / scale - inset;
                if rr_x <= l + 4.0 || b <= t + 4.0 {
                    continue;
                }
                let rrect = d2d_rrect(l, t, rr_x, b, 4.0);
                if let Some(ref hb) = halo_b {
                    dc.DrawRoundedRectangle(&rrect, hb, halo_thick, None);
                }
                if let Some(ref cb) = core_b {
                    dc.DrawRoundedRectangle(&rrect, cb, core_thick, None);
                }
            }
        });
    }
}

impl Drop for LimitBorderOverlay {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
