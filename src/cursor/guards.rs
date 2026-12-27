use crate::sys::elevation::{get_process_exe_name, get_window_class};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_RUNNING_D3D_FULL_SCREEN};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClipCursor, GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, GWL_STYLE, LLMHF_INJECTED, LLMHF_LOWER_IL_INJECTED,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WS_CAPTION,
    WS_THICKFRAME,
};

const TOUCH_PEN_SIGNATURE_MASK: u32 = 0xFFFF_FF00;
const TOUCH_PEN_SIGNATURE_VALUE: u32 = 0xFF51_5700;

const SHELL_CLASSES: &[&str] = &[
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
];

const EXCLUDED_BORDERLESS_EXES: &[&str] = &[
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "vivaldi.exe",
    "explorer.exe",
];

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    DisabledByUser,
    RescueHotkeyTriggered,
    NoTopology,
    FullscreenApp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullscreenProbe {
    Fullscreen,
    NotFullscreen,
    Indeterminate,
}

#[inline]
pub fn is_injected_event(flags: u32) -> bool {
    (flags & (LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED)) != 0
}

#[inline]
pub fn is_touch_or_pen_promoted(extra_info: usize) -> bool {
    ((extra_info as u32) & TOUCH_PEN_SIGNATURE_MASK) == TOUCH_PEN_SIGNATURE_VALUE
}

#[inline]
pub fn is_cursor_confined_to_subrect(clip: RECT, virtual_desktop: RECT) -> bool {
    if clip.right <= clip.left || clip.bottom <= clip.top {
        return false;
    }
    if virtual_desktop.right <= virtual_desktop.left
        || virtual_desktop.bottom <= virtual_desktop.top
    {
        return false;
    }
    const INSET_TOL: i32 = 2;
    clip.left > virtual_desktop.left + INSET_TOL
        || clip.top > virtual_desktop.top + INSET_TOL
        || clip.right < virtual_desktop.right - INSET_TOL
        || clip.bottom < virtual_desktop.bottom - INSET_TOL
}

pub fn is_cursor_confined_live() -> bool {
    unsafe {
        let mut clip = RECT::default();
        if GetClipCursor(&mut clip).is_err() {
            return false;
        }
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        let vdesk = RECT {
            left: vx,
            top: vy,
            right: vx + vw,
            bottom: vy + vh,
        };
        is_cursor_confined_to_subrect(clip, vdesk)
    }
}

/// Probes whether a fullscreen game / D3D exclusive app currently owns the foreground.
/// Explicitly excludes `QUNS_BUSY` so fullscreen browser videos and presentations do not pause bridging.
/// Returns `Indeterminate` on unknown/failing foreground queries so callers keep their prior state.
pub fn probe_fullscreen_state() -> FullscreenProbe {
    unsafe {
        if let Ok(state) = SHQueryUserNotificationState() {
            if state == QUNS_RUNNING_D3D_FULL_SCREEN {
                return FullscreenProbe::Fullscreen;
            }
        }

        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return FullscreenProbe::Indeterminate;
        }

        let cls = get_window_class(fg);
        if SHELL_CLASSES.iter().any(|c| c.eq_ignore_ascii_case(&cls)) {
            return FullscreenProbe::NotFullscreen;
        }

        let mut win_rc = RECT::default();
        if GetWindowRect(fg, &mut win_rc).is_err() {
            return FullscreenProbe::Indeterminate;
        }

        let style = GetWindowLongPtrW(fg, GWL_STYLE) as u32;
        let has_chrome = (style & (WS_CAPTION.0 | WS_THICKFRAME.0)) != 0;
        if has_chrome {
            return FullscreenProbe::NotFullscreen;
        }

        let hmon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return FullscreenProbe::Indeterminate;
        }

        let mon = mi.rcMonitor;
        let covers_monitor = win_rc.left <= mon.left + 1
            && win_rc.top <= mon.top + 1
            && win_rc.right >= mon.right - 1
            && win_rc.bottom >= mon.bottom - 1;
        if !covers_monitor {
            return FullscreenProbe::NotFullscreen;
        }

        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        let exe = get_process_exe_name(pid).to_ascii_lowercase();
        if EXCLUDED_BORDERLESS_EXES.iter().any(|e| *e == exe) {
            return FullscreenProbe::NotFullscreen;
        }

        FullscreenProbe::Fullscreen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_injected_and_touch_pen_signatures() {
        assert!(!is_injected_event(0));
        assert!(is_injected_event(LLMHF_INJECTED));
        assert!(is_injected_event(LLMHF_LOWER_IL_INJECTED));
        assert!(is_injected_event(LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED));

        assert!(!is_touch_or_pen_promoted(0));
        assert!(!is_touch_or_pen_promoted(0x1234_5678));
        assert!(is_touch_or_pen_promoted(0xFF51_5700));
        assert!(is_touch_or_pen_promoted(0xFF51_5780));
        assert!(is_touch_or_pen_promoted(0xFF51_57FF));
        assert!(!is_touch_or_pen_promoted(0xFF51_5800));
    }

    #[test]
    fn cursor_confinement_detects_subrect_only() {
        let vdesk = RECT {
            left: -2560,
            top: 0,
            right: 2560,
            bottom: 3200,
        };
        assert!(!is_cursor_confined_to_subrect(vdesk, vdesk));
        assert!(!is_cursor_confined_to_subrect(
            RECT {
                left: -2559,
                top: 0,
                right: 2559,
                bottom: 3200
            },
            vdesk
        ));
        assert!(is_cursor_confined_to_subrect(
            RECT {
                left: 0,
                top: 0,
                right: 2560,
                bottom: 1600
            },
            vdesk
        ));
        assert!(is_cursor_confined_to_subrect(
            RECT {
                left: 500,
                top: 400,
                right: 1200,
                bottom: 900
            },
            vdesk
        ));
    }
}
