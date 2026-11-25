use crate::core::geometry::{scale_for_dpi, FrameInsets, RectI};
use crate::sys::recovery::{snapshot_from_rect, WindowSnapshot};
use crate::sys::theme::{apply_dwm_border_color, apply_dwm_corners};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWCP_DONOTROUND,
};
use windows::Win32::UI::Shell::ITaskbarList;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsHungAppWindow,
    IsWindow, SendMessageTimeoutW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, GWL_EXSTYLE, GWL_STYLE, GW_HWNDPREV, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST,
    MINMAXINFO, SMTO_ABORTIFHUNG, SWP_ASYNCWINDOWPOS, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOWNOACTIVATE, WM_GETMINMAXINFO,
    WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};

static RESTACK_GUARD: AtomicBool = AtomicBool::new(false);

pub struct RestackGuard;

impl RestackGuard {
    pub fn try_enter() -> Option<Self> {
        if RESTACK_GUARD
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            Some(Self)
        } else {
            None
        }
    }
}

impl Drop for RestackGuard {
    fn drop(&mut self) {
        RESTACK_GUARD.store(false, Ordering::SeqCst);
    }
}

pub fn is_restacking() -> bool {
    RESTACK_GUARD.load(Ordering::SeqCst)
}

pub fn get_extended_frame_insets(hwnd: HWND) -> FrameInsets {
    unsafe {
        let mut wr = RECT::default();
        if GetWindowRect(hwnd, &mut wr).is_err() {
            return FrameInsets::default();
        }
        let mut ext = RECT::default();
        let hr = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut ext as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        );
        if hr.is_err() {
            return FrameInsets::default();
        }
        FrameInsets::from_rects(RectI::from(wr), RectI::from(ext))
    }
}

pub fn capture_snapshot(hwnd: HWND) -> Option<WindowSnapshot> {
    unsafe {
        if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let orig_style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let orig_ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let mut orig_rect = RECT::default();
        GetWindowRect(hwnd, &mut orig_rect).ok()?;
        Some(snapshot_from_rect(
            hwnd,
            pid,
            orig_style,
            orig_ex_style,
            orig_rect,
        ))
    }
}

/// Applies fused DWM/Taskbar styling while keeping every app's own titlebar intact.
pub fn apply_fused_child_styles(
    hwnd: HWND,
    snap: &mut WindowSnapshot,
    taskbar: Option<&ITaskbarList>,
) {
    unsafe {
        apply_dwm_corners(hwnd, DWMWCP_DONOTROUND);
        // DWMWA_COLOR_NONE = 0xFFFFFFFE
        apply_dwm_border_color(hwnd, 0xFFFF_FFFE);

        let mut ex_style = snap.orig_ex_style;
        ex_style |= WS_EX_TOOLWINDOW.0 as isize;
        ex_style &= !(WS_EX_APPWINDOW.0 as isize);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style);

        if let Some(tb) = taskbar {
            if tb.DeleteTab(hwnd).is_ok() {
                snap.hidden_from_taskbar = true;
            }
        }

        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        );
    }
}

/// Repositions cross-process panes in lockstep during moves (synchronous DWM offset update
/// for responsive windows so panes never trail behind; async fallback if hung) and non-blocking
/// async updates during resizes.
pub fn reposition_panes(items: &[(HWND, RectI, bool)]) {
    unsafe {
        for &(hwnd, outer_rect, nosize) in items {
            if !IsWindow(Some(hwnd)).as_bool() {
                continue;
            }
            let mut flags = SWP_NOACTIVATE | SWP_NOZORDER;
            if nosize {
                flags |= SWP_NOSIZE;
                if IsHungAppWindow(hwnd).as_bool() {
                    flags |= SWP_ASYNCWINDOWPOS;
                }
            } else {
                flags |= SWP_ASYNCWINDOWPOS;
            }
            let _ = SetWindowPos(
                hwnd,
                None,
                outer_rect.left,
                outer_rect.top,
                outer_rect.width(),
                outer_rect.height(),
                flags,
            );
        }
    }
}

/// Queries the target window's minimum visible dimensions via `WM_GETMINMAXINFO`
/// combined with compact DPI-scaled baselines per window family.
pub fn query_window_min_visible_size(
    hwnd: HWND,
    class_name: &str,
    insets: FrameInsets,
    dpi: u32,
) -> (i32, i32) {
    let (base_w_96, base_h_96) = match class_name {
        "CabinetWClass" => (260, 180),
        "Chrome_WidgetWin_1" | "Chrome_WidgetWin_0" | "MozillaWindowClass" => (300, 200),
        "CASCADIA_HOSTING_WINDOW_CLASS" => (220, 140),
        _ => (200, 140),
    };
    let mut min_w = scale_for_dpi(base_w_96, dpi);
    let mut min_h = scale_for_dpi(base_h_96, dpi);

    unsafe {
        let mut mmi = MINMAXINFO::default();
        let mut res: usize = 0;
        let ok = SendMessageTimeoutW(
            hwnd,
            WM_GETMINMAXINFO,
            WPARAM(0),
            LPARAM((&mut mmi as *mut MINMAXINFO) as isize),
            SMTO_ABORTIFHUNG,
            30,
            Some(&mut res),
        );
        if ok.0 != 0 {
            if mmi.ptMinTrackSize.x > 0 {
                let vis_x = (mmi.ptMinTrackSize.x - insets.left - insets.right)
                    .clamp(120, scale_for_dpi(720, dpi));
                min_w = min_w.max(vis_x);
            }
            if mmi.ptMinTrackSize.y > 0 {
                let vis_y = (mmi.ptMinTrackSize.y - insets.top - insets.bottom)
                    .clamp(80, scale_for_dpi(540, dpi));
                min_h = min_h.max(vis_y);
            }
        }
    }
    (min_w, min_h)
}

/// Atomically restacks a fused group in Z-order:
/// Top-to-bottom: `[LimitOverlay? -> Splitters/Edges... -> Active Pane -> Sibling Panes... -> Host Frame]`.
pub fn restack_group_zorder(
    frame_hwnd: HWND,
    panes: &[HWND],
    active_pane: Option<HWND>,
    splitters: &[HWND],
    limit_overlay_hwnd: Option<HWND>,
    always_on_top: bool,
    bring_to_front: bool,
) {
    let Some(_guard) = RestackGuard::try_enter() else {
        return;
    };
    unsafe {
        if !IsWindow(Some(frame_hwnd)).as_bool() {
            return;
        }

        let clear_topmost_if_set = |hwnd: HWND| {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            if (ex & WS_EX_TOPMOST.0 as isize) != 0 {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_NOTOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER,
                );
            }
        };

        let valid_active =
            active_pane.filter(|&a| IsWindow(Some(a)).as_bool() && panes.contains(&a));

        let mut order: Vec<HWND> = Vec::with_capacity(splitters.len() + panes.len() + 2);
        let mut push_unique = |h: HWND| {
            if !h.0.is_null() && IsWindow(Some(h)).as_bool() && !order.contains(&h) {
                order.push(h);
            }
        };
        if let Some(lim) = limit_overlay_hwnd {
            push_unique(lim);
        }
        for &s in splitters {
            push_unique(s);
        }
        if let Some(active) = valid_active {
            push_unique(active);
        }
        for &p in panes {
            if Some(p) != valid_active {
                push_unique(p);
            }
        }
        push_unique(frame_hwnd);

        let flags_for = |h: HWND| {
            let mut flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER;
            if IsHungAppWindow(h).as_bool() {
                flags |= SWP_ASYNCWINDOWPOS;
            }
            flags
        };

        if always_on_top {
            for &hwnd in order.iter().rev() {
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags_for(hwnd));
            }
        } else if bring_to_front {
            // Pulse bottom-to-top through HWND_TOPMOST -> HWND_NOTOPMOST so Windows 11 lifts
            // cross-process panes (Antigravity, Explorer, PowerShell, etc.) above any covering app.
            for &hwnd in order.iter().rev() {
                let f = flags_for(hwnd);
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, f);
                let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, f);
            }
        } else {
            for &hwnd in &order {
                clear_topmost_if_set(hwnd);
            }
            // Anchor directly after the first non-group, non-topmost window above frame_hwnd
            // so background maintenance preserves relative stack position without jumping over foreground apps.
            let mut anchor: Option<HWND> = None;
            let mut cursor = frame_hwnd;
            for _ in 0..256 {
                let Ok(prev_win) = GetWindow(cursor, GW_HWNDPREV) else {
                    break;
                };
                if prev_win.0.is_null() {
                    break;
                }
                if !order.contains(&prev_win) {
                    let ex = GetWindowLongPtrW(prev_win, GWL_EXSTYLE);
                    if (ex & WS_EX_TOPMOST.0 as isize) == 0 {
                        anchor = Some(prev_win);
                        break;
                    }
                }
                cursor = prev_win;
            }

            let mut prev = anchor;
            for &hwnd in &order {
                let insert_after = prev.unwrap_or(HWND_TOP);
                let _ = SetWindowPos(hwnd, Some(insert_after), 0, 0, 0, 0, flags_for(hwnd));
                prev = Some(hwnd);
            }
        }
    }
}

pub fn hide_panes_for_minimize(panes: &[HWND], splitters: &[HWND]) {
    let Some(_guard) = RestackGuard::try_enter() else {
        return;
    };
    unsafe {
        for &s in splitters {
            if IsWindow(Some(s)).as_bool() {
                let _ = ShowWindow(s, SW_HIDE);
            }
        }
        for &p in panes {
            if IsWindow(Some(p)).as_bool() {
                let _ = ShowWindow(p, SW_HIDE);
            }
        }
    }
}

pub fn show_panes_on_restore(panes: &[HWND], splitters: &[HWND]) {
    let Some(_guard) = RestackGuard::try_enter() else {
        return;
    };
    unsafe {
        for &p in panes {
            if IsWindow(Some(p)).as_bool() {
                let _ = ShowWindow(p, SW_SHOWNOACTIVATE);
            }
        }
        for &s in splitters {
            if IsWindow(Some(s)).as_bool() {
                let _ = ShowWindow(s, SW_SHOWNOACTIVATE);
            }
        }
    }
}

pub fn activate_window_safely(hwnd: HWND) {
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}
