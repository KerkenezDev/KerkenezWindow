use crate::core::config::CursorBridgeConfig;
use crate::cursor::guards::{probe_fullscreen_state, FullscreenProbe, PauseReason};
use crate::cursor::hook::{MouseHookWorker, SharedBridgeState};
use crate::desk::DeskSnapshot;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, PostMessageW, PostThreadMessageW, MSG, WM_APP, WM_HOTKEY, WM_QUIT,
};

pub const WM_KERKENEZ_BRIDGE_RESCUE: u32 = WM_APP + 63;
const RESCUE_HOTKEY_ID: i32 = 0x4B57; // "KW"

struct RescueHotkeyThread {
    thread_id: Arc<AtomicU32>,
    join: Option<JoinHandle<()>>,
}

impl RescueHotkeyThread {
    fn start(shared: Arc<SharedBridgeState>, notify_hwnd: HWND) -> Option<Self> {
        let hwnd_raw = notify_hwnd.0 as isize;
        let (ready_tx, ready_rx) = mpsc::channel::<bool>();
        let thread_id = Arc::new(AtomicU32::new(0));
        let tid_worker = Arc::clone(&thread_id);

        let join = thread::spawn(move || unsafe {
            let tid = GetCurrentThreadId();
            tid_worker.store(tid, Ordering::SeqCst);

            let registered = RegisterHotKey(
                None,
                RESCUE_HOTKEY_ID,
                MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT,
                b'M' as u32,
            )
            .is_ok();
            let _ = ready_tx.send(registered);
            if !registered {
                return;
            }

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_HOTKEY && msg.wParam.0 as i32 == RESCUE_HOTKEY_ID {
                    // Instant kill-switch before posting to controller thread.
                    shared.config.active_enabled.store(false, Ordering::SeqCst);
                    let hwnd = HWND(hwnd_raw as *mut c_void);
                    if !hwnd.0.is_null() {
                        let _ = PostMessageW(
                            Some(hwnd),
                            WM_KERKENEZ_BRIDGE_RESCUE,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            }

            let _ = UnregisterHotKey(None, RESCUE_HOTKEY_ID);
        });

        let _ = ready_rx.recv();
        Some(Self {
            thread_id,
            join: Some(join),
        })
    }

    fn stop(&mut self) {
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

impl Drop for RescueHotkeyThread {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct CursorBridgeController {
    shared: Arc<SharedBridgeState>,
    user_enabled: bool,
    pause_in_fullscreen: bool,
    has_topology: bool,
    fullscreen_paused: bool,
    rescue_triggered: bool,
    notify_hwnd: HWND,
    hook_worker: Option<MouseHookWorker>,
    rescue_thread: Option<RescueHotkeyThread>,
}

impl CursorBridgeController {
    pub fn new(notify_hwnd: HWND, cfg: &CursorBridgeConfig) -> Self {
        let shared = Arc::new(SharedBridgeState::new(cfg));
        let mut ctrl = Self {
            shared,
            user_enabled: cfg.enabled,
            pause_in_fullscreen: cfg.pause_in_fullscreen,
            has_topology: false,
            fullscreen_paused: false,
            rescue_triggered: false,
            notify_hwnd,
            hook_worker: None,
            rescue_thread: None,
        };
        ctrl.refresh_fullscreen_state();
        ctrl
    }

    /// Hot-swaps the active `PreparedTopology` under the live hook without tearing down `WH_MOUSE_LL`.
    pub fn update_snapshot(&mut self, snapshot: Option<Arc<DeskSnapshot>>) {
        let topo = snapshot.map(|s| Arc::new(s.topology.clone()));
        self.has_topology = topo.as_ref().is_some_and(|t| t.displays.len() >= 2);
        self.shared.swap_topology(topo);
        self.refresh_fullscreen_state();
        self.reconcile_hook_state();
    }

    /// Updates runtime parameters atomically without tearing down `WH_MOUSE_LL` unless enable/pause changed.
    pub fn update_config(&mut self, cfg: &CursorBridgeConfig) {
        let re_enabled = !self.user_enabled && cfg.enabled;
        self.user_enabled = cfg.enabled;
        self.pause_in_fullscreen = cfg.pause_in_fullscreen;
        if re_enabled {
            self.rescue_triggered = false;
        }
        self.shared.config.update(cfg);
        self.refresh_fullscreen_state();
        self.reconcile_hook_state();
    }

    /// Called on `EVENT_SYSTEM_FOREGROUND` (reused from `manager.rs`) or periodic guard timer.
    /// Returns `true` if the effective pause reason changed.
    pub fn on_foreground_changed(&mut self) -> bool {
        let prev = self.pause_reason();
        self.refresh_fullscreen_state();
        self.reconcile_hook_state();
        self.pause_reason() != prev
    }

    pub fn on_rescue_hotkey_triggered(&mut self) {
        self.rescue_triggered = true;
        self.user_enabled = false;
        self.reconcile_hook_state();
    }

    pub fn wants_guard_timer(&self) -> bool {
        self.user_enabled && self.has_topology && self.pause_in_fullscreen && !self.rescue_triggered
    }

    pub fn pause_reason(&self) -> Option<PauseReason> {
        if self.rescue_triggered {
            return Some(PauseReason::RescueHotkeyTriggered);
        }
        if !self.user_enabled {
            return Some(PauseReason::DisabledByUser);
        }
        if !self.has_topology {
            return Some(PauseReason::NoTopology);
        }
        if self.pause_in_fullscreen && self.fullscreen_paused {
            return Some(PauseReason::FullscreenApp);
        }
        None
    }

    pub fn is_paused_fullscreen(&self) -> bool {
        self.pause_reason() == Some(PauseReason::FullscreenApp)
    }

    pub fn stop(&mut self) {
        self.shared
            .config
            .active_enabled
            .store(false, Ordering::SeqCst);
        if let Some(mut worker) = self.hook_worker.take() {
            worker.stop();
        }
        if let Some(mut rescue) = self.rescue_thread.take() {
            rescue.stop();
        }
    }

    fn want_active(&self) -> bool {
        self.pause_reason().is_none()
    }

    fn refresh_fullscreen_state(&mut self) {
        if !self.pause_in_fullscreen {
            self.fullscreen_paused = false;
            return;
        }
        match probe_fullscreen_state() {
            FullscreenProbe::Fullscreen => self.fullscreen_paused = true,
            FullscreenProbe::NotFullscreen => self.fullscreen_paused = false,
            FullscreenProbe::Indeterminate => {
                // Fail-safe: keep existing pause state rather than guessing not-fullscreen.
            }
        }
    }

    fn reconcile_hook_state(&mut self) {
        // Keep rescue hotkey alive whenever the user has bridging enabled with a valid topology,
        // even during temporary fullscreen pauses.
        let want_rescue = self.user_enabled && self.has_topology && !self.rescue_triggered;
        if want_rescue && self.rescue_thread.is_none() {
            self.rescue_thread =
                RescueHotkeyThread::start(Arc::clone(&self.shared), self.notify_hwnd);
        } else if !want_rescue {
            if let Some(mut rescue) = self.rescue_thread.take() {
                rescue.stop();
            }
        }

        let want = self.want_active();
        if want {
            self.shared
                .config
                .active_enabled
                .store(true, Ordering::SeqCst);
            if self.hook_worker.is_none() {
                self.hook_worker = MouseHookWorker::start(Arc::clone(&self.shared));
            }
        } else {
            self.shared
                .config
                .active_enabled
                .store(false, Ordering::SeqCst);
            if let Some(mut worker) = self.hook_worker.take() {
                worker.stop();
            }
        }
    }
}

impl Drop for CursorBridgeController {
    fn drop(&mut self) {
        self.stop();
    }
}
