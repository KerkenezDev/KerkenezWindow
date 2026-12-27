use crate::sys::elevation::{is_eligible_top_level_window, is_window_accessible};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetCursorPos, GetSystemMetrics, GetWindowRect, IsZoomed, KillTimer,
    PostMessageW, SendMessageTimeoutW, SetTimer, EVENT_SYSTEM_MOVESIZEEND,
    EVENT_SYSTEM_MOVESIZESTART, GA_ROOT, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTLEFT,
    HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, SMTO_ABORTIFHUNG, SM_SWAPBUTTON, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_APP, WM_NCHITTEST,
};

pub const WM_KERKENEZ_DRAG_END: u32 = WM_APP + 11;
pub const WM_KERKENEZ_CHILD_MOVESIZE_END: u32 = WM_APP + 12;
pub const DRAG_POLL_TIMER_ID: usize = 9001;

#[derive(Debug, Clone, Copy)]
pub struct ActiveDrag {
    pub hwnd: HWND,
    pub accessible: bool,
    pub initial_rect: RECT,
    pub confirmed_move: bool,
}

#[derive(Debug, Clone, Copy)]
pub enum DragPoll {
    Active(ActiveDrag),
    EndedPosted,
    Inactive,
}

struct DragHookState {
    hook: Option<HWINEVENTHOOK>,
    notify_hwnd: HWND,
    active_drag: Option<ActiveDrag>,
}

static ACTIVE_DRAG_ATOMIC: AtomicBool = AtomicBool::new(false);

thread_local! {
    static STATE: RefCell<DragHookState> = RefCell::new(DragHookState {
        hook: None,
        notify_hwnd: HWND::default(),
        active_drag: None,
    });
}

/// Lock-free cross-thread query used by the `WH_MOUSE_LL` cursor bridge thread.
pub fn is_window_drag_active() -> bool {
    ACTIVE_DRAG_ATOMIC.load(Ordering::Relaxed)
}

unsafe fn primary_mouse_button_down() -> bool {
    let swapped = GetSystemMetrics(SM_SWAPBUTTON) != 0;
    let vk = if swapped { VK_RBUTTON } else { VK_LBUTTON };
    (GetAsyncKeyState(vk.0 as i32) & (0x8000u16 as i16)) != 0
}

fn is_resize_hit(hit: isize) -> bool {
    let h = hit as u32;
    (h >= HTLEFT && h <= HTBOTTOMRIGHT)
        || matches!(
            h,
            HTLEFT | HTRIGHT | HTTOP | HTTOPLEFT | HTTOPRIGHT | HTBOTTOM | HTBOTTOMLEFT | HTBOTTOMRIGHT
        )
}

fn cursor_on_resize_border(hit: u32, pt: POINT, rc: RECT) -> bool {
    match hit {
        HTTOP => (pt.y - rc.top).abs() <= 6,
        HTBOTTOM => (pt.y - rc.bottom).abs() <= 12,
        HTLEFT => (pt.x - rc.left).abs() <= 12,
        HTRIGHT => (pt.x - rc.right).abs() <= 12,
        HTTOPLEFT => (pt.x - rc.left).abs() <= 14 && (pt.y - rc.top).abs() <= 14,
        HTTOPRIGHT => (pt.x - rc.right).abs() <= 14 && (pt.y - rc.top).abs() <= 14,
        HTBOTTOMLEFT => (pt.x - rc.left).abs() <= 14 && (pt.y - rc.bottom).abs() <= 14,
        HTBOTTOMRIGHT => (pt.x - rc.right).abs() <= 14 && (pt.y - rc.bottom).abs() <= 14,
        _ => false,
    }
}

/// Returns `true` when window dimensions changed while at least one horizontal edge AND one
/// vertical edge stayed pinned to `initial`, distinguishing true border/corner resizes from
/// un-maximize, un-snap, and cross-monitor DPI moves.
pub fn is_anchored_edge_resize(initial: RECT, current: RECT) -> bool {
    let init_w = initial.right - initial.left;
    let init_h = initial.bottom - initial.top;
    let cur_w = current.right - current.left;
    let cur_h = current.bottom - current.top;
    if (cur_w - init_w).abs() <= 8 && (cur_h - init_h).abs() <= 8 {
        return false;
    }
    let horiz_pinned =
        (current.left - initial.left).abs() <= 2 || (current.right - initial.right).abs() <= 2;
    let vert_pinned =
        (current.top - initial.top).abs() <= 2 || (current.bottom - initial.bottom).abs() <= 2;
    horiz_pinned && vert_pinned
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // OBJID_WINDOW == 0, CHILDID_SELF == 0
    if id_object != 0 || id_child != 0 {
        return;
    }

    match event {
        EVENT_SYSTEM_MOVESIZESTART => {
            let root = GetAncestor(hwnd, GA_ROOT);
            let target = if !root.0.is_null() { root } else { hwnd };
            if !is_eligible_top_level_window(target) {
                return;
            }
            if !primary_mouse_button_down() {
                return;
            }
            let mut rc = RECT::default();
            if GetWindowRect(target, &mut rc).is_err() {
                return;
            }
            let zoomed = IsZoomed(target).as_bool();
            let mut confirmed_move = zoomed;
            if !zoomed {
                let mut pt = POINT::default();
                if GetCursorPos(&mut pt).is_ok() {
                    let lparam = ((pt.y & 0xFFFF) << 16) | (pt.x & 0xFFFF);
                    let mut hit: usize = 0;
                    let res = SendMessageTimeoutW(
                        target,
                        WM_NCHITTEST,
                        WPARAM(0),
                        LPARAM(lparam as isize),
                        SMTO_ABORTIFHUNG,
                        30,
                        Some(&mut hit),
                    );
                    if res.0 != 0 && hit == HTCAPTION as usize {
                        confirmed_move = true;
                    } else if res.0 != 0
                        && is_resize_hit(hit as isize)
                        && cursor_on_resize_border(hit as u32, pt, rc)
                    {
                        return;
                    }
                    if !confirmed_move
                        && pt.x > rc.left + 12
                        && pt.x < rc.right - 12
                        && pt.y > rc.top + 8
                        && pt.y < rc.top + 56
                    {
                        confirmed_move = true;
                    }
                }
            }
            let accessible = is_window_accessible(target);
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.active_drag = Some(ActiveDrag {
                    hwnd: target,
                    accessible,
                    initial_rect: rc,
                    confirmed_move,
                });
                ACTIVE_DRAG_ATOMIC.store(true, Ordering::Relaxed);
                if !st.notify_hwnd.0.is_null() {
                    let _ = SetTimer(Some(st.notify_hwnd), DRAG_POLL_TIMER_ID, 16, None);
                }
            });
        }
        EVENT_SYSTEM_MOVESIZEEND => {
            let ended = STATE.with(|s| {
                let mut st = s.borrow_mut();
                let drag = st.active_drag.take();
                ACTIVE_DRAG_ATOMIC.store(false, Ordering::Relaxed);
                if !st.notify_hwnd.0.is_null() {
                    let _ = KillTimer(Some(st.notify_hwnd), DRAG_POLL_TIMER_ID);
                    if let Some(d) = drag {
                        let _ = PostMessageW(
                            Some(st.notify_hwnd),
                            WM_KERKENEZ_DRAG_END,
                            WPARAM(d.hwnd.0 as usize),
                            LPARAM(if d.accessible { 1 } else { 0 }),
                        );
                    }
                    if !hwnd.0.is_null() {
                        let _ = PostMessageW(
                            Some(st.notify_hwnd),
                            WM_KERKENEZ_CHILD_MOVESIZE_END,
                            WPARAM(hwnd.0 as usize),
                            LPARAM(0),
                        );
                    }
                }
                drag
            });
            let _ = ended;
        }
        _ => {}
    }
}

pub fn install_drag_hook(notify_hwnd: HWND) -> bool {
    STATE.with(|s| {
        s.borrow_mut().notify_hwnd = notify_hwnd;
    });
    unsafe {
        let hook = SetWinEventHook(
            EVENT_SYSTEM_MOVESIZESTART,
            EVENT_SYSTEM_MOVESIZEEND,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        if hook.is_invalid() {
            STATE.with(|s| {
                s.borrow_mut().notify_hwnd = HWND::default();
            });
            return false;
        }
        STATE.with(|s| {
            s.borrow_mut().hook = Some(hook);
        });
        true
    }
}

pub fn uninstall_drag_hook() {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        if let Some(hook) = st.hook.take() {
            unsafe {
                let _ = UnhookWinEvent(hook);
            }
        }
        if !st.notify_hwnd.0.is_null() {
            unsafe {
                let _ = KillTimer(Some(st.notify_hwnd), DRAG_POLL_TIMER_ID);
            }
        }
        st.active_drag = None;
        ACTIVE_DRAG_ATOMIC.store(false, Ordering::Relaxed);
    });
}

/// Called from `notify_hwnd` on `WM_TIMER(DRAG_POLL_TIMER_ID)` ONLY during an active drag.
/// Returns `DragPoll::Active` while moving, `DragPoll::EndedPosted` when it just posted
/// `WM_KERKENEZ_DRAG_END`, or `DragPoll::Inactive` if no drag is active.
pub fn poll_active_drag() -> DragPoll {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        let Some(mut drag) = st.active_drag else {
            ACTIVE_DRAG_ATOMIC.store(false, Ordering::Relaxed);
            if !st.notify_hwnd.0.is_null() {
                unsafe {
                    let _ = KillTimer(Some(st.notify_hwnd), DRAG_POLL_TIMER_ID);
                }
            }
            return DragPoll::Inactive;
        };
        unsafe {
            // Safety net: if primary button was released and MOVESIZEEND was missed, terminate cleanly.
            if !primary_mouse_button_down() {
                st.active_drag = None;
                ACTIVE_DRAG_ATOMIC.store(false, Ordering::Relaxed);
                if !st.notify_hwnd.0.is_null() {
                    let _ = KillTimer(Some(st.notify_hwnd), DRAG_POLL_TIMER_ID);
                    let _ = PostMessageW(
                        Some(st.notify_hwnd),
                        WM_KERKENEZ_DRAG_END,
                        WPARAM(drag.hwnd.0 as usize),
                        LPARAM(if drag.accessible { 1 } else { 0 }),
                    );
                }
                return DragPoll::EndedPosted;
            }
            if !drag.confirmed_move {
                let mut rc = RECT::default();
                if GetWindowRect(drag.hwnd, &mut rc).is_ok() {
                    if is_anchored_edge_resize(drag.initial_rect, rc) {
                        st.active_drag = None;
                        ACTIVE_DRAG_ATOMIC.store(false, Ordering::Relaxed);
                        if !st.notify_hwnd.0.is_null() {
                            let _ = KillTimer(Some(st.notify_hwnd), DRAG_POLL_TIMER_ID);
                            let _ = PostMessageW(
                                Some(st.notify_hwnd),
                                WM_KERKENEZ_DRAG_END,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                        return DragPoll::EndedPosted;
                    }
                    let init_w = drag.initial_rect.right - drag.initial_rect.left;
                    let init_h = drag.initial_rect.bottom - drag.initial_rect.top;
                    let cur_w = rc.right - rc.left;
                    let cur_h = rc.bottom - rc.top;
                    if (cur_w - init_w).abs() > 8 || (cur_h - init_h).abs() > 8 {
                        drag.initial_rect = rc;
                        drag.confirmed_move = true;
                        st.active_drag = Some(drag);
                    }
                }
            }
        }
        DragPoll::Active(drag)
    })
}

pub fn has_active_drag() -> bool {
    STATE.with(|s| s.borrow().active_drag.is_some())
}

pub fn cancel_active_drag() {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.active_drag = None;
        ACTIVE_DRAG_ATOMIC.store(false, Ordering::Relaxed);
        if !st.notify_hwnd.0.is_null() {
            unsafe {
                let _ = KillTimer(Some(st.notify_hwnd), DRAG_POLL_TIMER_ID);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(l: i32, t: i32, r: i32, b: i32) -> RECT {
        RECT {
            left: l,
            top: t,
            right: r,
            bottom: b,
        }
    }

    #[test]
    fn anchored_edge_resize_distinguishes_resizes_from_moves_and_unsnap() {
        let base = rect(100, 100, 900, 700);
        // Pure moves and sub-threshold jitter -> false
        assert!(!is_anchored_edge_resize(base, rect(250, 180, 1050, 780)));
        assert!(!is_anchored_edge_resize(base, rect(100, 100, 904, 704)));

        // Un-maximize / un-snap / cross-monitor DPI resize (both horz & vert edges shift) -> false
        assert!(!is_anchored_edge_resize(
            rect(0, 0, 1920, 1032),
            rect(320, 40, 1400, 820)
        ));
        assert!(!is_anchored_edge_resize(
            rect(0, 0, 960, 1032),
            rect(180, 60, 1180, 760)
        ));

        // Left/right/top/bottom and corner resizes -> true
        assert!(is_anchored_edge_resize(base, rect(180, 100, 900, 700)));
        assert!(is_anchored_edge_resize(base, rect(100, 100, 1100, 700)));
        assert!(is_anchored_edge_resize(base, rect(100, 160, 900, 700)));
        assert!(is_anchored_edge_resize(base, rect(100, 100, 900, 820)));
        assert!(is_anchored_edge_resize(base, rect(160, 150, 900, 700)));
        assert!(is_anchored_edge_resize(base, rect(100, 100, 1050, 840)));
    }
}
