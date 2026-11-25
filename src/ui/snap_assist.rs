use crate::core::geometry::{scale_for_dpi, RectI};
use crate::sys::elevation::WindowCandidate;
use crate::sys::theme::{apply_dwm_backdrop, apply_dwm_corners, apply_dwm_dark_mode, ThemeColors};
use crate::ui::d2d::{d2d_rect, d2d_rrect, draw_text_str, make_brush, DCompContext, DCompSurface};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
};
use windows::Win32::Graphics::Dwm::{
    DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties, DWMSBT_TRANSIENTWINDOW, DWMWCP_DONOTROUND,
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE,
};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, LoadCursorW, PostMessageW,
    RegisterClassExW, SetWindowLongPtrW, SetWindowPos, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA,
    IDC_ARROW, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, WM_ACTIVATE, WM_APP, WM_DESTROY,
    WM_LBUTTONDOWN, WM_MOUSEMOVE, WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_POPUP,
};

pub const WM_KERKENEZ_ASSIST_EVENT: u32 = WM_APP + 20;
const ASSIST_CLASS: &str = "Kerkenez_SnapAssist";

#[derive(Debug, Clone)]
pub enum SnapAssistEvent {
    SelectedWindow {
        group_id: u64,
        zone_id: usize,
        hwnd: HWND,
    },
    RefreshSlot {
        group_id: u64,
    },
    RemoveSlot {
        group_id: u64,
        zone_id: usize,
    },
    SlotActivated {
        group_id: u64,
    },
}

thread_local! {
    static ASSIST_EVENTS: RefCell<VecDeque<SnapAssistEvent>> = RefCell::new(VecDeque::new());
    static ASSIST_CTRL_HWND: RefCell<HWND> = RefCell::new(HWND::default());
    static ASSIST_CLASS_INIT: RefCell<bool> = const { RefCell::new(false) };
}

pub fn set_assist_controller_hwnd(hwnd: HWND) {
    ASSIST_CTRL_HWND.with(|c| *c.borrow_mut() = hwnd);
}

pub fn drain_assist_events() -> Vec<SnapAssistEvent> {
    ASSIST_EVENTS.with(|q| q.borrow_mut().drain(..).collect())
}

fn push_assist_event(ev: SnapAssistEvent) {
    ASSIST_EVENTS.with(|q| q.borrow_mut().push_back(ev));
    let ctrl = ASSIST_CTRL_HWND.with(|c| *c.borrow());
    if !ctrl.0.is_null() {
        unsafe {
            let _ = PostMessageW(Some(ctrl), WM_KERKENEZ_ASSIST_EVENT, WPARAM(0), LPARAM(0));
        }
    }
}

fn ensure_assist_class() {
    ASSIST_CLASS_INIT.with(|init| {
        if *init.borrow() {
            return;
        }
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let cls_w: Vec<u16> = ASSIST_CLASS.encode_utf16().chain(Some(0)).collect();
            let arrow = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            let _ = RegisterClassExW(&WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(assist_wnd_proc),
                hInstance: hinst,
                hCursor: arrow,
                hbrBackground: HBRUSH::default(),
                lpszClassName: PCWSTR(cls_w.as_ptr()),
                ..Default::default()
            });
        }
        *init.borrow_mut() = true;
    });
}

fn slot_rect_from_zone(zone_rect: RectI, dpi: u32) -> RectI {
    let pad = scale_for_dpi(4, dpi);
    let l = zone_rect.left + pad;
    let t = zone_rect.top + pad;
    let r = (zone_rect.right - pad).max(l + 80);
    let b = (zone_rect.bottom - pad).max(t + 60);
    RectI::new(l, t, r, b)
}

struct AssistCard {
    candidate: WindowCandidate,
    card_rect_px: RectI,
    thumb: isize,
    visible: bool,
}

struct AssistInner {
    group_id: u64,
    zone_id: usize,
    hwnd: HWND,
    surface: DCompSurface,
    header_fmt: IDWriteTextFormat,
    label_fmt: IDWriteTextFormat,
    theme: ThemeColors,
    dpi: u32,
    last_rect: RectI,
    width_px: i32,
    height_px: i32,
    all_candidates: Vec<WindowCandidate>,
    cards: Vec<AssistCard>,
    refresh_btn_px: RectI,
    remove_btn_px: RectI,
    hovered_card: Option<usize>,
    hovered_refresh: bool,
    hovered_remove: bool,
    tracking: bool,
}

/// Persistent in-place program selector filling an unoccupied zone inside a fused group.
pub struct SnapAssistOverlay {
    inner: Box<AssistInner>,
}

impl SnapAssistOverlay {
    pub fn show(
        ctx: Rc<DCompContext>,
        group_id: u64,
        zone_id: usize,
        zone_rect: RectI,
        dpi: u32,
        theme: ThemeColors,
        candidates: Vec<WindowCandidate>,
    ) -> windows::core::Result<Self> {
        ensure_assist_class();
        unsafe {
            let eff_dpi = dpi.max(96);
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let cls_w: Vec<u16> = ASSIST_CLASS.encode_utf16().chain(Some(0)).collect();
            let empty: Vec<u16> = vec![0];

            let win_rect = slot_rect_from_zone(zone_rect, eff_dpi);

            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                PCWSTR(cls_w.as_ptr()),
                PCWSTR(empty.as_ptr()),
                WS_POPUP,
                win_rect.left,
                win_rect.top,
                win_rect.width(),
                win_rect.height(),
                None,
                None,
                Some(hinst),
                None,
            )?;

            apply_dwm_dark_mode(hwnd, theme.dark_mode);
            apply_dwm_backdrop(hwnd, DWMSBT_TRANSIENTWINDOW);
            apply_dwm_corners(hwnd, DWMWCP_DONOTROUND);

            let surface = DCompSurface::new(
                ctx.clone(),
                hwnd,
                win_rect.width() as u32,
                win_rect.height() as u32,
            )?;
            let header_fmt = ctx.create_text_format("Segoe UI Variable Text", 13.0, true, false)?;
            let label_fmt = ctx.create_text_format("Segoe UI Variable Text", 11.5, false, false)?;

            let mut inner = Box::new(AssistInner {
                group_id,
                zone_id,
                hwnd,
                surface,
                header_fmt,
                label_fmt,
                theme,
                dpi: eff_dpi,
                last_rect: win_rect,
                width_px: win_rect.width(),
                height_px: win_rect.height(),
                all_candidates: Vec::new(),
                cards: Vec::new(),
                refresh_btn_px: RectI::default(),
                remove_btn_px: RectI::default(),
                hovered_card: None,
                hovered_refresh: false,
                hovered_remove: false,
                tracking: false,
            });
            inner.populate_cards(candidates);

            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                (&mut *inner as *mut AssistInner) as isize,
            );
            inner.render();
            let _ = SetWindowPos(
                hwnd,
                None,
                win_rect.left,
                win_rect.top,
                win_rect.width(),
                win_rect.height(),
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW,
            );
            Ok(Self { inner })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.inner.hwnd
    }

    pub fn set_zone_id(&mut self, zone_id: usize) {
        self.inner.zone_id = zone_id;
    }

    pub fn update_bounds(&mut self, zone_rect: RectI, dpi: u32, theme: ThemeColors) {
        let eff_dpi = dpi.max(96);
        let win_rect = slot_rect_from_zone(zone_rect, eff_dpi);
        let moved = win_rect.left != self.inner.last_rect.left
            || win_rect.top != self.inner.last_rect.top;
        let sized = win_rect.width() != self.inner.width_px
            || win_rect.height() != self.inner.height_px;
        let theme_changed = theme.dark_mode != self.inner.theme.dark_mode
            || (theme.accent.r - self.inner.theme.accent.r).abs() > 0.01
            || (theme.accent.g - self.inner.theme.accent.g).abs() > 0.01
            || (theme.accent.b - self.inner.theme.accent.b).abs() > 0.01;
        let dpi_changed = eff_dpi != self.inner.dpi;

        if moved || sized {
            self.inner.last_rect = win_rect;
            unsafe {
                let flags = if sized {
                    SWP_NOACTIVATE | SWP_NOZORDER
                } else {
                    windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE
                        | SWP_NOACTIVATE
                        | SWP_NOZORDER
                };
                let _ = SetWindowPos(
                    self.inner.hwnd,
                    None,
                    win_rect.left,
                    win_rect.top,
                    win_rect.width(),
                    win_rect.height(),
                    flags,
                );
            }
        }

        if sized || dpi_changed || theme_changed {
            self.inner.dpi = eff_dpi;
            self.inner.theme = theme;
            if theme_changed {
                apply_dwm_dark_mode(self.inner.hwnd, theme.dark_mode);
            }
            if sized {
                self.inner.width_px = win_rect.width();
                self.inner.height_px = win_rect.height();
                let _ = self
                    .inner
                    .surface
                    .resize(win_rect.width() as u32, win_rect.height() as u32);
            }
            self.inner.layout_cards_and_buttons();
            self.inner.render();
        }
    }

    pub fn refresh_candidates(&mut self, candidates: Vec<WindowCandidate>) {
        let same = candidates.len() == self.inner.all_candidates.len()
            && candidates
                .iter()
                .zip(self.inner.all_candidates.iter())
                .all(|(a, b)| {
                    a.hwnd == b.hwnd && a.title == b.title && a.accessible == b.accessible
                });
        if same {
            return;
        }
        self.inner.hovered_card = None;
        self.inner.populate_cards(candidates);
        self.inner.render();
    }

    pub fn set_theme(&mut self, theme: ThemeColors) {
        self.inner.theme = theme;
        apply_dwm_dark_mode(self.inner.hwnd, theme.dark_mode);
        self.inner.render();
    }
}

impl Drop for SnapAssistOverlay {
    fn drop(&mut self) {
        self.inner.unregister_thumbs();
        unsafe {
            SetWindowLongPtrW(self.inner.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.inner.hwnd);
        }
    }
}

impl AssistInner {
    fn unregister_thumbs(&mut self) {
        unsafe {
            for c in &mut self.cards {
                if c.thumb != 0 {
                    let _ = DwmUnregisterThumbnail(c.thumb);
                    c.thumb = 0;
                }
            }
        }
    }

    fn populate_cards(&mut self, candidates: Vec<WindowCandidate>) {
        self.unregister_thumbs();
        self.cards.clear();
        self.all_candidates = candidates.clone();

        for cand in candidates.into_iter().take(9) {
            let thumb_id = if cand.accessible {
                unsafe { DwmRegisterThumbnail(self.hwnd, cand.hwnd).unwrap_or(0) }
            } else {
                0
            };
            self.cards.push(AssistCard {
                candidate: cand,
                card_rect_px: RectI::default(),
                thumb: thumb_id,
                visible: false,
            });
        }
        self.layout_cards_and_buttons();
    }

    fn layout_cards_and_buttons(&mut self) {
        let pad_x = scale_for_dpi(12, self.dpi);
        let header_h = scale_for_dpi(40, self.dpi);
        let gap = scale_for_dpi(8, self.dpi);

        let btn_y = scale_for_dpi(8, self.dpi);
        let btn_h = scale_for_dpi(24, self.dpi);
        let remove_w = scale_for_dpi(26, self.dpi);
        let refresh_w = scale_for_dpi(58, self.dpi);
        let btn_gap = scale_for_dpi(6, self.dpi);

        let remove_right = (self.width_px - pad_x).max(pad_x + remove_w);
        self.remove_btn_px = RectI::new(
            (remove_right - remove_w).max(0),
            btn_y,
            remove_right,
            btn_y + btn_h,
        );
        self.refresh_btn_px = RectI::new(
            (self.remove_btn_px.left - btn_gap - refresh_w).max(0),
            btn_y,
            (self.remove_btn_px.left - btn_gap).max(0),
            btn_y + btn_h,
        );

        let avail_w = (self.width_px - pad_x * 2).max(100);
        let cols = ((avail_w + gap) / (scale_for_dpi(165, self.dpi) + gap)).clamp(1, 3);
        let card_w = ((avail_w - (cols - 1) * gap) / cols).max(80);
        let card_h = ((card_w as f32) * 0.66).round().max(52.0) as i32;
        let max_rows = ((self.height_px - header_h - pad_x) / (card_h + gap)).max(1);
        let max_cards = (cols * max_rows).min(9) as usize;

        let thumb_pad = scale_for_dpi(5, self.dpi);
        let label_h = scale_for_dpi(24, self.dpi);

        for (idx, card) in self.cards.iter_mut().enumerate() {
            if idx < max_cards {
                let r = (idx as i32) / cols;
                let c = (idx as i32) % cols;
                let x = pad_x + c * (card_w + gap);
                let y = header_h + r * (card_h + gap);
                let card_rect = RectI::new(x, y, x + card_w, y + card_h);
                card.card_rect_px = card_rect;
                card.visible = card_rect.bottom <= self.height_px - 2 || idx == 0;

                if card.thumb != 0 {
                    unsafe {
                        let dst_avail = RectI::new(
                            card_rect.left + thumb_pad,
                            card_rect.top + label_h,
                            (card_rect.right - thumb_pad).max(card_rect.left + thumb_pad + 10),
                            (card_rect.bottom - thumb_pad).max(card_rect.top + label_h + 10),
                        );
                        let src_size =
                            DwmQueryThumbnailSourceSize(card.thumb).unwrap_or(SIZE { cx: 16, cy: 9 });
                        let dst_rect = fit_aspect_rect(dst_avail, src_size.cx, src_size.cy);
                        let props = DWM_THUMBNAIL_PROPERTIES {
                            dwFlags: DWM_TNP_RECTDESTINATION
                                | DWM_TNP_VISIBLE
                                | DWM_TNP_OPACITY
                                | DWM_TNP_SOURCECLIENTAREAONLY,
                            rcDestination: dst_rect.into(),
                            opacity: 255,
                            fVisible: BOOL::from(card.visible),
                            fSourceClientAreaOnly: false.into(),
                            ..Default::default()
                        };
                        let _ = DwmUpdateThumbnailProperties(card.thumb, &props);
                    }
                }
            } else {
                card.visible = false;
                if card.thumb != 0 {
                    unsafe {
                        let props = DWM_THUMBNAIL_PROPERTIES {
                            dwFlags: DWM_TNP_VISIBLE,
                            fVisible: false.into(),
                            ..Default::default()
                        };
                        let _ = DwmUpdateThumbnailProperties(card.thumb, &props);
                    }
                }
            }
        }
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
                dc.FillRoundedRectangle(&d2d_rrect(0.5, 0.5, w - 0.5, h - 0.5, 6.0), &bg);
            }
            if let Ok(br) = make_brush(dc, self.theme.bar_border) {
                dc.DrawRoundedRectangle(&d2d_rrect(0.5, 0.5, w - 0.5, h - 0.5, 6.0), &br, 1.0, None);
            }

            let title = if self.cards.is_empty() {
                "Empty slot"
            } else {
                "Select a window"
            };
            let title_right = (self.refresh_btn_px.left as f32 / scale - 8.0).max(40.0);
            if let Ok(tb) = make_brush(dc, self.theme.text_primary) {
                draw_text_str(
                    dc,
                    title,
                    &self.header_fmt,
                    d2d_rect(12.0, 8.0, title_right, 34.0),
                    &tb,
                );
            }

            // Refresh button
            let rf = self.refresh_btn_px;
            let rf_r = d2d_rrect(
                rf.left as f32 / scale,
                rf.top as f32 / scale,
                rf.right as f32 / scale,
                rf.bottom as f32 / scale,
                5.0,
            );
            let rf_bg = if self.hovered_refresh {
                self.theme.button_hover_bg
            } else {
                self.theme.card_surface
            };
            if let Ok(b) = make_brush(dc, rf_bg) {
                dc.FillRoundedRectangle(&rf_r, &b);
            }
            if let Ok(br) = make_brush(dc, self.theme.card_border) {
                dc.DrawRoundedRectangle(&rf_r, &br, 1.0, None);
            }
            if let Ok(tb) = make_brush(dc, self.theme.text_primary) {
                let _ = self.label_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
                draw_text_str(dc, "Refresh", &self.label_fmt, rf_r.rect, &tb);
                let _ = self.label_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            }

            // Remove ('×') button
            let rm = self.remove_btn_px;
            let rm_r = d2d_rrect(
                rm.left as f32 / scale,
                rm.top as f32 / scale,
                rm.right as f32 / scale,
                rm.bottom as f32 / scale,
                5.0,
            );
            let rm_bg = if self.hovered_remove {
                self.theme.close_hover_bg
            } else {
                self.theme.card_surface
            };
            if let Ok(b) = make_brush(dc, rm_bg) {
                dc.FillRoundedRectangle(&rm_r, &b);
            }
            if let Ok(br) = make_brush(dc, self.theme.card_border) {
                dc.DrawRoundedRectangle(&rm_r, &br, 1.0, None);
            }
            let rm_fg = if self.hovered_remove {
                D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                }
            } else {
                self.theme.text_primary
            };
            if let Ok(tb) = make_brush(dc, rm_fg) {
                let _ = self.label_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
                draw_text_str(dc, "\u{00D7}", &self.label_fmt, rm_r.rect, &tb);
                let _ = self.label_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            }

            if self.cards.is_empty() {
                if let Ok(db) = make_brush(dc, self.theme.text_secondary) {
                    let _ = self.label_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
                    draw_text_str(
                        dc,
                        "Open an app, then click Refresh\nor click \u{00D7} to remove this slot",
                        &self.label_fmt,
                        d2d_rect(14.0, (h * 0.42).max(46.0), w - 14.0, h - 14.0),
                        &db,
                    );
                    let _ = self.label_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
                }
                return;
            }

            let card_bg = make_brush(dc, self.theme.card_surface).ok();
            let card_hover = make_brush(dc, self.theme.accent_fill_subtle).ok();
            let card_border = make_brush(dc, self.theme.card_border).ok();
            let accent_border = make_brush(dc, self.theme.accent).ok();
            let txt_b = make_brush(dc, self.theme.text_primary).ok();
            let dim_b = make_brush(dc, self.theme.text_secondary).ok();

            for (i, card) in self.cards.iter().enumerate() {
                if !card.visible {
                    continue;
                }
                let l = card.card_rect_px.left as f32 / scale;
                let t = card.card_rect_px.top as f32 / scale;
                let r = card.card_rect_px.right as f32 / scale;
                let b = card.card_rect_px.bottom as f32 / scale;
                let rr = d2d_rrect(l, t, r, b, 6.0);

                let hovered = self.hovered_card == Some(i) && card.candidate.accessible;
                if hovered {
                    if let Some(ref hb) = card_hover {
                        dc.FillRoundedRectangle(&rr, hb);
                    }
                    if let Some(ref ab) = accent_border {
                        dc.DrawRoundedRectangle(&rr, ab, 1.5, None);
                    }
                } else {
                    if let Some(ref cb) = card_bg {
                        dc.FillRoundedRectangle(&rr, cb);
                    }
                    if let Some(ref br) = card_border {
                        dc.DrawRoundedRectangle(&rr, br, 1.0, None);
                    }
                }

                let title = if card.candidate.accessible {
                    card.candidate.title.as_str()
                } else {
                    "[Elevated \u{2014} cannot fuse]"
                };
                let tb_opt = if card.candidate.accessible {
                    txt_b.as_ref()
                } else {
                    dim_b.as_ref()
                };
                if let Some(tb) = tb_opt {
                    draw_text_str(
                        dc,
                        title,
                        &self.label_fmt,
                        d2d_rect(l + 8.0, t + 4.0, r - 8.0, t + 22.0),
                        tb,
                    );
                }
            }
        });
    }
}

fn fit_aspect_rect(dst: RectI, src_w: i32, src_h: i32) -> RectI {
    if src_w <= 0 || src_h <= 0 || dst.width() <= 0 || dst.height() <= 0 {
        return dst;
    }
    let sx = dst.width() as f32 / src_w as f32;
    let sy = dst.height() as f32 / src_h as f32;
    let s = sx.min(sy);
    let w = (src_w as f32 * s).round() as i32;
    let h = (src_h as f32 * s).round() as i32;
    let left = dst.left + (dst.width() - w) / 2;
    let top = dst.top + (dst.height() - h) / 2;
    RectI::new(left, top, left + w, top + h)
}

unsafe extern "system" fn assist_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AssistInner;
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
            let next_refresh = inner.refresh_btn_px.contains_pt(lx, ly);
            let next_remove = inner.remove_btn_px.contains_pt(lx, ly);
            let next_card = if !next_refresh && !next_remove {
                inner
                    .cards
                    .iter()
                    .position(|c| c.visible && c.card_rect_px.contains_pt(lx, ly))
            } else {
                None
            };
            if next_refresh != inner.hovered_refresh
                || next_remove != inner.hovered_remove
                || next_card != inner.hovered_card
            {
                inner.hovered_refresh = next_refresh;
                inner.hovered_remove = next_remove;
                inner.hovered_card = next_card;
                inner.render();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            inner.tracking = false;
            if inner.hovered_refresh || inner.hovered_remove || inner.hovered_card.is_some() {
                inner.hovered_refresh = false;
                inner.hovered_remove = false;
                inner.hovered_card = None;
                inner.render();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let lx = (lparam.0 & 0xFFFF) as i16 as i32;
            let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if inner.refresh_btn_px.contains_pt(lx, ly) {
                push_assist_event(SnapAssistEvent::RefreshSlot {
                    group_id: inner.group_id,
                });
                return LRESULT(0);
            }
            if inner.remove_btn_px.contains_pt(lx, ly) {
                push_assist_event(SnapAssistEvent::RemoveSlot {
                    group_id: inner.group_id,
                    zone_id: inner.zone_id,
                });
                return LRESULT(0);
            }
            if let Some(idx) = inner
                .cards
                .iter()
                .position(|c| c.visible && c.card_rect_px.contains_pt(lx, ly))
            {
                let cand = &inner.cards[idx].candidate;
                if cand.accessible {
                    push_assist_event(SnapAssistEvent::SelectedWindow {
                        group_id: inner.group_id,
                        zone_id: inner.zone_id,
                        hwnd: cand.hwnd,
                    });
                }
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) != 0 {
                push_assist_event(SnapAssistEvent::SlotActivated {
                    group_id: inner.group_id,
                });
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
