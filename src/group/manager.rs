use crate::core::config::AppConfig;
use crate::core::geometry::{
    default_floating_bounds, scale_for_dpi, visible_to_outer_rect, FrameInsets, RectI,
    TOP_BAR_HEIGHT_96,
};
use crate::core::layout::{templates_for_aspect, AspectClass, Divider, LayoutNode, ZoneRect};
use crate::core::workspace::{
    PaneLaunchKind, SavedFramePlacement, SavedPane, WorkspaceConfig, WORKSPACE_SCHEMA_VERSION,
};
use crate::cursor::{CursorBridgeController, WM_KERKENEZ_BRIDGE_RESCUE};
use crate::desk::{DeskManager, DeskStatus, WM_KERKENEZ_DESK_UPDATED};
use crate::sys::drag_hook::{
    cancel_active_drag, has_active_drag, install_drag_hook, poll_active_drag, uninstall_drag_hook,
    DragPoll, DRAG_POLL_TIMER_ID, WM_KERKENEZ_CHILD_MOVESIZE_END, WM_KERKENEZ_DRAG_END,
};
use crate::sys::elevation::{
    enumerate_eligible_windows, get_process_exe_name, get_window_class, get_window_title,
    is_eligible_top_level_window, is_window_accessible,
};
use crate::sys::recovery::{
    clear_journal, restore_window_snapshot, save_journal, trim_working_set, WindowSnapshot,
};
use crate::sys::theme::{read_system_theme, ThemeColors};
use crate::sys::window_ops::{
    activate_window_safely, apply_fused_child_styles, capture_snapshot,
    get_extended_frame_insets, hide_panes_for_minimize, is_restacking,
    query_window_min_visible_size, reposition_panes, restack_group_zorder, show_panes_on_restore,
};
use crate::sys::app_integration::{
    add_start_menu_and_desktop_shortcuts, is_start_with_windows_enabled,
    set_start_with_windows_elevated, shortcuts_status, StartupChangeResult,
};
use crate::sys::workspace_os::{
    capture_explorer_folder_path, capture_pane_spec, ensure_kwindow_file_association,
    get_window_aumid, launch_saved_pane, open_folder_in_explorer, paths_roughly_equal,
    show_save_workspace_dialog, LaunchHandle, COPYDATA_OPEN_WORKSPACE,
    WM_KERKENEZ_SHOW_CONFIGURATOR,
};
use crate::ui::configurator::{
    drain_configurator_events, set_configurator_controller_hwnd, ConfiguratorEvent,
    ConfiguratorPopup, ConfiguratorState, StatusPillKind, WM_KERKENEZ_CONFIG_EVENT,
};
use crate::ui::d2d::DCompContext;
use crate::ui::group_frame::{
    drain_ui_events, set_ui_controller_hwnd, GroupFrameWindow, GroupMenuAction, GroupMenuPopup,
    LayoutPickerPopup, ResizeEdgeSide, ResizeEdgeWindow, SplitterStripWindow, UiEvent,
    WM_KERKENEZ_FRAME_SYNC, WM_KERKENEZ_PROCESS_EVENTS, WM_KERKENEZ_RESTACK,
    WM_KERKENEZ_SPLITTER_DRAG,
};
use crate::ui::icon::build_group_taskbar_icons;
use crate::ui::limit_border::{LimitBorderOverlay, LIMIT_BORDER_TIMER_ID};
use crate::ui::snap_assist::{
    drain_assist_events, set_assist_controller_hwnd, SnapAssistEvent, SnapAssistOverlay,
    WM_KERKENEZ_ASSIST_EVENT,
};
use crate::ui::snap_bar::{
    is_snap_bar_timer, monitor_info_at_point, SnapBarController, SnapDropSelection,
};
use crate::ui::tray::{
    launch_kerkenez_desk_calibrate, TrayAction, TrayIcon, TrayStatus, WM_KERKENEZ_TRAY,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Shell::{ITaskbarList, TaskbarList};
use windows::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos,
    GetForegroundWindow, GetWindowLongPtrW, GetWindowThreadProcessId, IsWindow, KillTimer,
    PostMessageW, PostQuitMessage, RegisterClassExW, SetTimer, SetWindowLongPtrW, ShowWindow,
    EVENT_OBJECT_DESTROY, EVENT_SYSTEM_FOREGROUND, GWLP_USERDATA, MSGFLT_ALLOW, SW_MAXIMIZE,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_CLOSE, WM_COPYDATA, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DWMCOLORIZATIONCOLORCHANGED, WM_ENDSESSION, WM_POWERBROADCAST,
    WM_QUERYENDSESSION, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW,
};

const CTRL_CLASS: &str = "Kerkenez_Controller";
const CLOSE_AUDIT_TIMER_ID: usize = 9203;
const IDLE_CLEANUP_TIMER_ID: usize = 9204;
const WORKSPACE_LAUNCH_TIMER_ID: usize = 9205;
const DESK_RETRY_TIMER_ID: usize = 9206;
const DESK_RETRY_INTERVAL_MS: u32 = 1000;
const BRIDGE_GUARD_TIMER_ID: usize = 9207;
const BRIDGE_GUARD_INTERVAL_MS: u32 = 1000;
const PBT_APMRESUMESUSPEND: usize = 0x0007;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;

const WM_KERKENEZ_CHILD_FOREGROUND: u32 = WM_APP + 40;
const WM_KERKENEZ_CHILD_DESTROYED: u32 = WM_APP + 41;

thread_local! {
    static HOOK_NOTIFY_HWND: RefCell<HWND> = RefCell::new(HWND::default());
}

unsafe extern "system" fn group_win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    let notify = HOOK_NOTIFY_HWND.with(|h| *h.borrow());
    if notify.0.is_null() {
        return;
    }
    match event {
        EVENT_SYSTEM_FOREGROUND => {
            if !is_restacking() && !hwnd.0.is_null() {
                let _ = PostMessageW(
                    Some(notify),
                    WM_KERKENEZ_CHILD_FOREGROUND,
                    WPARAM(hwnd.0 as usize),
                    LPARAM(0),
                );
            }
        }
        EVENT_OBJECT_DESTROY => {
            if id_object == 0 && id_child == 0 && !hwnd.0.is_null() {
                let _ = PostMessageW(
                    Some(notify),
                    WM_KERKENEZ_CHILD_DESTROYED,
                    WPARAM(hwnd.0 as usize),
                    LPARAM(0),
                );
            }
        }
        _ => {}
    }
}

fn log_runtime_msg(context: &str, msg: &str) {
    let dir = AppConfig::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("error.log");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "[{secs}] {context}: {msg}");
    }
}

fn log_runtime_error(context: &str, err: &windows::core::Error) {
    log_runtime_msg(context, &format!("{err:?}"));
}

struct PendingPaneLaunch {
    zone_id: usize,
    spec: SavedPane,
    handle: Option<LaunchHandle>,
    launched_at: Option<Instant>,
    added_at: Instant,
}

struct PendingWorkspaceLaunch {
    group_id: u64,
    pre_existing: HashSet<isize>,
    claimed: HashSet<isize>,
    pending: Vec<PendingPaneLaunch>,
    last_explorer_spawn: Option<Instant>,
}

pub struct FusedPane {
    pub hwnd: HWND,
    pub title: String,
    pub insets: FrameInsets,
    pub snapshot: WindowSnapshot,
    pub last_visible_rect: RectI,
    pub last_outer_rect: RectI,
    pub last_outer_size: (i32, i32),
    pub has_applied_placement: bool,
    pub min_visible_w: i32,
    pub min_visible_h: i32,
}

pub struct FusedGroup {
    pub id: u64,
    pub frame: GroupFrameWindow,
    pub layout: LayoutNode,
    pub layout_template_id: String,
    pub panes: HashMap<usize, FusedPane>,
    pub empty_slots: HashMap<usize, SnapAssistOverlay>,
    pub splitters: Vec<SplitterStripWindow>,
    pub edge_strips: Vec<ResizeEdgeWindow>,
    pub active_zone: Option<usize>,
    pub always_on_top: bool,
    pub last_sync_frame_rect: RectI,
    pub last_move_sync: Instant,
    pub last_resize_sync: Instant,
    pub pending_close_until: Option<Instant>,
}

impl FusedGroup {
    pub fn pane_hwnds(&self) -> Vec<HWND> {
        self.panes.values().map(|p| p.hwnd).collect()
    }

    pub fn pane_and_slot_hwnds(&self) -> Vec<HWND> {
        let mut out: Vec<HWND> = self.panes.values().map(|p| p.hwnd).collect();
        out.extend(self.empty_slots.values().map(|s| s.hwnd()));
        out
    }

    pub fn pane_min_size_i32(&self, zone_id: usize, dpi: u32) -> (i32, i32) {
        if let Some(p) = self.panes.get(&zone_id) {
            (p.min_visible_w, p.min_visible_h)
        } else {
            (scale_for_dpi(180, dpi), scale_for_dpi(120, dpi))
        }
    }

    pub fn compute_min_frame_size(&self, dpi: u32) -> (i32, i32) {
        let (bw, bh) = self
            .layout
            .min_container_size(&|zid| self.pane_min_size_i32(zid, dpi));
        let cap_h = scale_for_dpi(TOP_BAR_HEIGHT_96, dpi);
        (bw + 2, bh + cap_h + 2)
    }

    pub fn compute_zones_with_pane_mins(&self, body: RectI, dpi: u32) -> Vec<ZoneRect> {
        self.layout.compute_zones_with_mins(body.to_rectf(), &|zid| {
            let (w, h) = self.pane_min_size_i32(zid, dpi);
            (w as f32, h as f32)
        })
    }

    pub fn compute_dividers_with_pane_mins(&self, body: RectI, dpi: u32) -> Vec<Divider> {
        self.layout.compute_dividers_with_mins(body.to_rectf(), &|zid| {
            let (w, h) = self.pane_min_size_i32(zid, dpi);
            (w as f32, h as f32)
        })
    }

    pub fn overlay_hwnds(&self) -> Vec<HWND> {
        let mut out: Vec<HWND> = self.splitters.iter().map(|s| s.hwnd()).collect();
        if !self.frame.is_minimized() && !self.frame.is_maximized_native() {
            out.extend(self.edge_strips.iter().map(|e| e.hwnd()));
        }
        out
    }

    pub fn all_overlay_hwnds(&self) -> Vec<HWND> {
        let mut out: Vec<HWND> = self.splitters.iter().map(|s| s.hwnd()).collect();
        out.extend(self.edge_strips.iter().map(|e| e.hwnd()));
        out
    }

    pub fn update_splitter_positions(&mut self, body: RectI, dpi: u32, theme: ThemeColors) {
        let divs = self.compute_dividers_with_pane_mins(body, dpi);
        let half_thick = scale_for_dpi(5, dpi).max(5);
        for (strip, d) in self.splitters.iter_mut().zip(divs.iter()) {
            let strip_rect = match d.axis {
                crate::core::layout::SplitAxis::Vertical => RectI::new(
                    d.split_pos.round() as i32 - half_thick,
                    d.span_start.round() as i32,
                    d.split_pos.round() as i32 + half_thick,
                    d.span_end.round() as i32,
                ),
                crate::core::layout::SplitAxis::Horizontal => RectI::new(
                    d.span_start.round() as i32,
                    d.split_pos.round() as i32 - half_thick,
                    d.span_end.round() as i32,
                    d.split_pos.round() as i32 + half_thick,
                ),
            };
            strip.update(strip_rect, dpi, theme);
        }
    }

    pub fn update_edge_strips(&mut self) {
        let show = !self.frame.is_minimized() && !self.frame.is_maximized_native();
        let fb = self.frame.client_bounds_screen();
        let dpi = self.frame.dpi();
        let cap_h = scale_for_dpi(TOP_BAR_HEIGHT_96, dpi);
        let out_pad = scale_for_dpi(7, dpi);
        let in_pad = scale_for_dpi(2, dpi);
        for edge in &mut self.edge_strips {
            let rect = match edge.side() {
                ResizeEdgeSide::Left => RectI::new(
                    fb.left - out_pad,
                    fb.top + cap_h,
                    fb.left + in_pad,
                    fb.bottom + out_pad,
                ),
                ResizeEdgeSide::Right => RectI::new(
                    fb.right - in_pad,
                    fb.top + cap_h,
                    fb.right + out_pad,
                    fb.bottom + out_pad,
                ),
                ResizeEdgeSide::Bottom => RectI::new(
                    fb.left - out_pad,
                    fb.bottom - in_pad,
                    fb.right + out_pad,
                    fb.bottom + out_pad,
                ),
            };
            edge.update(rect, dpi, show);
        }
    }

    pub fn active_pane_hwnd(&self) -> Option<HWND> {
        self.active_zone
            .and_then(|z| self.panes.get(&z))
            .map(|p| p.hwnd)
            .or_else(|| self.panes.values().next().map(|p| p.hwnd))
    }

    pub fn active_top_hwnd(&self) -> Option<HWND> {
        self.active_zone
            .and_then(|z| {
                self.panes
                    .get(&z)
                    .map(|p| p.hwnd)
                    .or_else(|| self.empty_slots.get(&z).map(|s| s.hwnd()))
            })
            .or_else(|| self.pane_and_slot_hwnds().into_iter().next())
    }

    pub fn find_zone_by_hwnd(&self, hwnd: HWND) -> Option<usize> {
        self.panes
            .iter()
            .find(|(_, p)| p.hwnd == hwnd)
            .map(|(z, _)| *z)
    }

    pub fn empty_zones_ordered(&self) -> Vec<usize> {
        self.layout
            .zone_ids()
            .into_iter()
            .filter(|z| !self.panes.contains_key(z))
            .collect()
    }

    pub fn composite_title(&self) -> String {
        let mut names: Vec<&str> = self
            .layout
            .zone_ids()
            .into_iter()
            .filter_map(|z| self.panes.get(&z))
            .map(|p| {
                let t = p.title.trim();
                if t.len() > 26 { &t[..26] } else { t }
            })
            .filter(|s| !s.is_empty())
            .collect();
        if names.is_empty() {
            "Fused Group".to_string()
        } else {
            names.truncate(3);
            names.join("  •  ")
        }
    }
}

pub struct GroupManager {
    ctrl_hwnd: HWND,
    ctx: Option<Rc<DCompContext>>,
    config: AppConfig,
    theme: ThemeColors,
    taskbar: Option<ITaskbarList>,

    snap_bar: Option<SnapBarController>,
    limit_border: Option<LimitBorderOverlay>,
    active_menu: Option<GroupMenuPopup>,
    active_layout_picker: Option<LayoutPickerPopup>,
    active_configurator: Option<ConfiguratorPopup>,
    last_configurator_dismissed: Option<Instant>,
    configurator_notice: Option<String>,
    start_with_windows_cached: bool,
    tray: Option<TrayIcon>,
    desk: DeskManager,
    cursor_bridge: CursorBridgeController,

    groups: HashMap<u64, FusedGroup>,
    next_group_id: u64,
    pending_launches: Vec<PendingWorkspaceLaunch>,

    fg_hook: Option<HWINEVENTHOOK>,
    destroy_hook: Option<HWINEVENTHOOK>,

    closing_audit_active: bool,
    shutting_down: bool,
}

impl GroupManager {
    pub fn create() -> windows::core::Result<Box<Self>> {
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let cls_w: Vec<u16> = CTRL_CLASS.encode_utf16().chain(Some(0)).collect();
            let _ = RegisterClassExW(&WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(ctrl_wnd_proc),
                hInstance: hinst,
                hbrBackground: HBRUSH::default(),
                lpszClassName: PCWSTR(cls_w.as_ptr()),
                ..Default::default()
            });

            let title_w: Vec<u16> = "KerkenezController".encode_utf16().chain(Some(0)).collect();
            let ctrl_hwnd = CreateWindowExW(
                Default::default(),
                PCWSTR(cls_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                Default::default(),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinst),
                None,
            )?;

            // Allow non-elevated Explorer / secondary launches to open workspaces or show configurator
            // even when this instance runs elevated. Do not allow WM_CLOSE from lower integrity.
            let _ = ChangeWindowMessageFilterEx(
                ctrl_hwnd,
                WM_KERKENEZ_SHOW_CONFIGURATOR,
                MSGFLT_ALLOW,
                None,
            );
            let _ = ChangeWindowMessageFilterEx(ctrl_hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);

            let config = AppConfig::load();
            let theme = read_system_theme();
            let start_with_windows_cached = is_start_with_windows_enabled();

            set_ui_controller_hwnd(ctrl_hwnd);
            set_assist_controller_hwnd(ctrl_hwnd);
            set_configurator_controller_hwnd(ctrl_hwnd);
            HOOK_NOTIFY_HWND.with(|h| *h.borrow_mut() = ctrl_hwnd);

            let fg_hook = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(group_win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            let destroy_hook = SetWinEventHook(
                EVENT_OBJECT_DESTROY,
                EVENT_OBJECT_DESTROY,
                None,
                Some(group_win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );

            let _ = install_drag_hook(ctrl_hwnd);

            let mut desk = DeskManager::new(config.cursor_bridge.desk_json_path_override.as_deref());
            let need_desk_retry = desk.reload_from_disk();
            desk.start_watcher(ctrl_hwnd);
            let mut cursor_bridge = CursorBridgeController::new(ctrl_hwnd, &config.cursor_bridge);
            cursor_bridge.update_snapshot(desk.active_snapshot());
            let tray = if config.show_tray_icon {
                Some(TrayIcon::new(
                    ctrl_hwnd,
                    TrayStatus {
                        bridge_enabled: config.cursor_bridge.enabled,
                        paused_fullscreen: cursor_bridge.is_paused_fullscreen(),
                        profile_label: desk.tray_profile_label(),
                    },
                ))
            } else {
                None
            };
            if need_desk_retry {
                let _ = SetTimer(Some(ctrl_hwnd), DESK_RETRY_TIMER_ID, DESK_RETRY_INTERVAL_MS, None);
            }
            if cursor_bridge.wants_guard_timer() {
                let _ = SetTimer(Some(ctrl_hwnd), BRIDGE_GUARD_TIMER_ID, BRIDGE_GUARD_INTERVAL_MS, None);
            }

            let mut mgr = Box::new(Self {
                ctrl_hwnd,
                ctx: None,
                config,
                theme,
                taskbar: None,
                snap_bar: None,
                limit_border: None,
                active_menu: None,
                active_layout_picker: None,
                active_configurator: None,
                last_configurator_dismissed: None,
                configurator_notice: None,
                start_with_windows_cached,
                tray,
                desk,
                cursor_bridge,
                groups: HashMap::new(),
                next_group_id: 1,
                pending_launches: Vec::new(),
                fg_hook: if fg_hook.is_invalid() { None } else { Some(fg_hook) },
                destroy_hook: if destroy_hook.is_invalid() { None } else { Some(destroy_hook) },
                closing_audit_active: false,
                shutting_down: false,
            });

            SetWindowLongPtrW(
                ctrl_hwnd,
                GWLP_USERDATA,
                (&mut *mgr as *mut GroupManager) as isize,
            );
            trim_working_set();
            Ok(mgr)
        }
    }

    fn ensure_ctx(&mut self) -> Option<Rc<DCompContext>> {
        if let Some(ref c) = self.ctx {
            return Some(c.clone());
        }
        match DCompContext::new() {
            Ok(c) => {
                self.ctx = Some(c.clone());
                Some(c)
            }
            Err(e) => {
                log_runtime_error("DCompContext::new", &e);
                None
            }
        }
    }

    fn ensure_taskbar(&mut self) {
        if self.taskbar.is_none() {
            unsafe {
                let tb: Option<ITaskbarList> =
                    CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok();
                if let Some(ref list) = tb {
                    let _ = list.HrInit();
                }
                self.taskbar = tb;
            }
        }
    }

    fn ensure_snap_bar(&mut self) -> Option<&mut SnapBarController> {
        if self.snap_bar.is_none() {
            let ctx = self.ensure_ctx()?;
            match SnapBarController::new(ctx, self.theme) {
                Ok(sb) => self.snap_bar = Some(sb),
                Err(e) => log_runtime_error("SnapBarController::new", &e),
            }
        }
        self.snap_bar.as_mut()
    }

    fn ensure_limit_border(&mut self) -> Option<&mut LimitBorderOverlay> {
        if self.limit_border.is_none() {
            let ctx = self.ensure_ctx()?;
            self.limit_border = LimitBorderOverlay::new(ctx).ok();
        }
        self.limit_border.as_mut()
    }

    fn clear_limit_border(&mut self) {
        if let Some(mut lb) = self.limit_border.take() {
            lb.clear(self.ctrl_hwnd);
        }
        if let Some(ref c) = self.ctx {
            c.trim();
        }
    }

    fn schedule_idle_cleanup(&self) {
        if self.groups.is_empty() {
            unsafe {
                let _ = SetTimer(Some(self.ctrl_hwnd), IDLE_CLEANUP_TIMER_ID, 2500, None);
            }
        }
    }

    fn run_idle_cleanup(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.ctrl_hwnd), IDLE_CLEANUP_TIMER_ID);
        }
        if self.groups.is_empty() && !has_active_drag() && self.pending_launches.is_empty() {
            if let Some(mut lb) = self.limit_border.take() {
                lb.clear(self.ctrl_hwnd);
            }
            if let Some(sb) = self.snap_bar.take() {
                sb.kill_timers(self.ctrl_hwnd);
            }
            self.active_menu = None;
            self.active_layout_picker = None;
            self.taskbar = None;
            if let Some(ref c) = self.ctx {
                c.trim();
            }
            self.ctx = None;
            trim_working_set();
        }
    }

    pub fn shutdown(&mut self) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        if let Some(mut t) = self.tray.take() {
            t.remove();
        }
        self.cursor_bridge.stop();
        self.desk.shutdown();
        uninstall_drag_hook();
        unsafe {
            if let Some(h) = self.fg_hook.take() {
                let _ = UnhookWinEvent(h);
            }
            if let Some(h) = self.destroy_hook.take() {
                let _ = UnhookWinEvent(h);
            }
            let _ = KillTimer(Some(self.ctrl_hwnd), CLOSE_AUDIT_TIMER_ID);
            let _ = KillTimer(Some(self.ctrl_hwnd), IDLE_CLEANUP_TIMER_ID);
            let _ = KillTimer(Some(self.ctrl_hwnd), WORKSPACE_LAUNCH_TIMER_ID);
            let _ = KillTimer(Some(self.ctrl_hwnd), DESK_RETRY_TIMER_ID);
            let _ = KillTimer(Some(self.ctrl_hwnd), BRIDGE_GUARD_TIMER_ID);
        }
        self.pending_launches.clear();
        if let Some(mut lb) = self.limit_border.take() {
            lb.clear(self.ctrl_hwnd);
        }
        if let Some(sb) = self.snap_bar.take() {
            sb.kill_timers(self.ctrl_hwnd);
        }
        self.active_menu = None;
        self.active_layout_picker = None;
        self.active_configurator = None;
        self.unfuse_all();
        self.taskbar = None;
        if let Some(ref c) = self.ctx {
            c.trim();
        }
        self.ctx = None;
        clear_journal();
    }

    fn is_hwnd_fused(&self, hwnd: HWND) -> bool {
        self.groups.values().any(|g| g.find_zone_by_hwnd(hwnd).is_some())
    }

    fn is_own_ui_hwnd(&self, hwnd: HWND) -> bool {
        if hwnd == self.ctrl_hwnd {
            return true;
        }
        if let Some(ref sb) = self.snap_bar {
            if hwnd == sb.bar_hwnd() || hwnd == sb.pill_hwnd() || hwnd == sb.ghost_hwnd() {
                return true;
            }
        }
        if let Some(ref lb) = self.limit_border {
            if hwnd == lb.hwnd() {
                return true;
            }
        }
        if let Some(ref m) = self.active_menu {
            if m.hwnd() == hwnd {
                return true;
            }
        }
        if let Some(ref lp) = self.active_layout_picker {
            if lp.hwnd() == hwnd {
                return true;
            }
        }
        if let Some(ref cfg) = self.active_configurator {
            if cfg.hwnd() == hwnd {
                return true;
            }
        }
        self.groups.values().any(|g| {
            g.frame.hwnd() == hwnd
                || g.splitters.iter().any(|s| s.hwnd() == hwnd)
                || g.edge_strips.iter().any(|e| e.hwnd() == hwnd)
                || g.empty_slots.values().any(|s| s.hwnd() == hwnd)
        })
    }

    fn candidate_exclude_hwnds(&self) -> Vec<HWND> {
        let mut exclude = Vec::new();
        for g in self.groups.values() {
            exclude.push(g.frame.hwnd());
            exclude.extend(g.pane_and_slot_hwnds());
            exclude.extend(g.all_overlay_hwnds());
        }
        exclude
    }

    fn persist_journal(&self) {
        let mut snaps = Vec::new();
        for g in self.groups.values() {
            for p in g.panes.values() {
                let mut s = p.snapshot.clone();
                s.hidden_via_sw_hide = g.frame.is_minimized();
                snaps.push(s);
            }
        }
        save_journal(&snaps);
    }

    fn create_group_from_drop(&mut self, dropped_hwnd: HWND, sel: SnapDropSelection) {
        if !is_eligible_top_level_window(dropped_hwnd)
            || !is_window_accessible(dropped_hwnd)
            || self.is_hwnd_fused(dropped_hwnd)
        {
            return;
        }

        unsafe {
            let _ = KillTimer(Some(self.ctrl_hwnd), IDLE_CLEANUP_TIMER_ID);
        }
        self.ensure_taskbar();
        let Some(ctx) = self.ensure_ctx() else {
            return;
        };

        let group_id = self.next_group_id;
        self.next_group_id += 1;

        let bounds = default_floating_bounds(sel.work_area);
        let Ok(frame) = GroupFrameWindow::new(
            ctx,
            group_id,
            bounds,
            sel.monitor_dpi,
            self.theme,
            "Fused Group".into(),
        ) else {
            return;
        };

        let mut edge_strips = Vec::with_capacity(3);
        for side in [
            ResizeEdgeSide::Left,
            ResizeEdgeSide::Right,
            ResizeEdgeSide::Bottom,
        ] {
            if let Ok(edge) = ResizeEdgeWindow::new(frame.hwnd(), side, sel.monitor_dpi) {
                edge_strips.push(edge);
            }
        }

        let mut group = FusedGroup {
            id: group_id,
            frame,
            layout: sel.template.root,
            layout_template_id: sel.template.id.to_string(),
            panes: HashMap::new(),
            empty_slots: HashMap::new(),
            splitters: Vec::new(),
            edge_strips,
            active_zone: Some(sel.zone_id),
            always_on_top: false,
            last_sync_frame_rect: RectI::default(),
            last_move_sync: Instant::now(),
            last_resize_sync: Instant::now(),
            pending_close_until: None,
        };

        if !self.attach_pane_to_group(&mut group, sel.zone_id, dropped_hwnd) {
            return;
        }

        let title = group.composite_title();
        group.frame.set_title(title);
        self.refresh_group_icon(&mut group);
        self.sync_empty_slots_for_group(&mut group);
        self.layout_and_stack_group(&mut group, true);
        self.groups.insert(group_id, group);
        self.persist_journal();
    }

    fn is_group_foreground(group: &FusedGroup) -> bool {
        let fg = unsafe { GetForegroundWindow() };
        !fg.0.is_null()
            && (fg == group.frame.hwnd() || group.pane_and_slot_hwnds().contains(&fg))
    }

    fn attach_pane_to_group(
        &self,
        group: &mut FusedGroup,
        zone_id: usize,
        hwnd: HWND,
    ) -> bool {
        if !is_window_accessible(hwnd) {
            return false;
        }
        let Some(mut snapshot) = capture_snapshot(hwnd) else {
            return false;
        };
        let class_name = get_window_class(hwnd);
        let _exe_name = get_process_exe_name(snapshot.pid);
        let title = get_window_title(hwnd);
        let insets = get_extended_frame_insets(hwnd);
        let dpi = group.frame.dpi();
        let (min_visible_w, min_visible_h) =
            query_window_min_visible_size(hwnd, &class_name, insets, dpi);

        apply_fused_child_styles(hwnd, &mut snapshot, self.taskbar.as_ref());

        group.panes.insert(
            zone_id,
            FusedPane {
                hwnd,
                title,
                insets,
                snapshot,
                last_visible_rect: RectI::default(),
                last_outer_rect: RectI::default(),
                last_outer_size: (0, 0),
                has_applied_placement: false,
                min_visible_w,
                min_visible_h,
            },
        );
        true
    }

    fn layout_and_stack_group(&mut self, group: &mut FusedGroup, flush_dwm: bool) {
        if group.frame.is_minimized() {
            return;
        }
        let dpi = group.frame.dpi();
        let (min_fw, min_fh) = group.compute_min_frame_size(dpi);
        group.frame.set_min_size(min_fw, min_fh);

        let cur_bounds = group.frame.client_bounds_screen();
        if cur_bounds.width() < min_fw || cur_bounds.height() < min_fh {
            group.frame.set_bounds(RectI::new(
                cur_bounds.left,
                cur_bounds.top,
                cur_bounds.left + cur_bounds.width().max(min_fw),
                cur_bounds.top + cur_bounds.height().max(min_fh),
            ));
        }

        let body = group.frame.body_bounds_screen();
        group.last_sync_frame_rect = group.frame.client_bounds_screen();
        let zones = group.compute_zones_with_pane_mins(body, dpi);

        let mut placements = Vec::with_capacity(group.panes.len());
        for z in &zones {
            let vis_rect = RectI::from_rectf(z.rect);
            if let Some(pane) = group.panes.get_mut(&z.zone_id) {
                pane.last_visible_rect = vis_rect;
                let outer_rect = visible_to_outer_rect(vis_rect, pane.insets);
                let outer_sz = (outer_rect.width(), outer_rect.height());
                let nosize = pane.has_applied_placement && outer_sz == pane.last_outer_size;
                pane.last_outer_rect = outer_rect;
                pane.last_outer_size = outer_sz;
                pane.has_applied_placement = true;
                placements.push((pane.hwnd, outer_rect, nosize));
            } else if let Some(slot) = group.empty_slots.get_mut(&z.zone_id) {
                slot.update_bounds(vis_rect, dpi, self.theme);
            }
        }
        reposition_panes(&placements);

        // Rebuild / reposition interactive divider strips (10px hit target centered on seam)
        let divs = group.compute_dividers_with_pane_mins(body, dpi);
        let half_thick = scale_for_dpi(5, dpi).max(5);
        let mut new_splitters = Vec::with_capacity(divs.len());
        let mut old_splitters = std::mem::take(&mut group.splitters);

        for d in &divs {
            let strip_rect = match d.axis {
                crate::core::layout::SplitAxis::Vertical => RectI::new(
                    d.split_pos.round() as i32 - half_thick,
                    d.span_start.round() as i32,
                    d.split_pos.round() as i32 + half_thick,
                    d.span_end.round() as i32,
                ),
                crate::core::layout::SplitAxis::Horizontal => RectI::new(
                    d.span_start.round() as i32,
                    d.split_pos.round() as i32 - half_thick,
                    d.span_end.round() as i32,
                    d.split_pos.round() as i32 + half_thick,
                ),
            };
            if let Some(pos) = old_splitters
                .iter()
                .position(|s| s.split_id() == d.split_id && s.axis() == d.axis)
            {
                let mut existing = old_splitters.swap_remove(pos);
                existing.update(strip_rect, dpi, self.theme);
                new_splitters.push(existing);
            } else if let Some(ctx) = self.ensure_ctx() {
                if let Ok(strip) = SplitterStripWindow::new(
                    ctx,
                    group.id,
                    d.split_id,
                    d.axis,
                    strip_rect,
                    dpi,
                    self.theme,
                ) {
                    new_splitters.push(strip);
                }
            }
        }
        drop(old_splitters);
        group.splitters = new_splitters;
        group.update_edge_strips();

        let pane_hwnds = group.pane_and_slot_hwnds();
        let active_hwnd = group.active_top_hwnd();
        let overlay_hwnds = group.overlay_hwnds();
        let bring_to_front = flush_dwm || Self::is_group_foreground(group);
        restack_group_zorder(
            group.frame.hwnd(),
            &pane_hwnds,
            active_hwnd,
            &overlay_hwnds,
            None,
            group.always_on_top,
            bring_to_front,
        );

        if flush_dwm {
            unsafe {
                let _ = DwmFlush();
            }
        }
    }

    fn sync_group_bounds_fast(&mut self, group_id: u64, size_changed: bool) {
        let Some(group) = self.groups.get_mut(&group_id) else {
            return;
        };
        if group.frame.is_minimized() {
            return;
        }
        let frame_rect = group.frame.client_bounds_screen();
        if frame_rect == group.last_sync_frame_rect && !size_changed {
            return;
        }

        let body = group.frame.body_bounds_screen();
        let dpi = group.frame.dpi();
        // Always update splitters and outer edge strips at 0ms latency so resize chrome tracks the cursor.
        group.update_splitter_positions(body, dpi, self.theme);
        group.update_edge_strips();

        let now = Instant::now();
        if size_changed {
            if now.duration_since(group.last_resize_sync) < Duration::from_millis(12) {
                return;
            }
            group.last_resize_sync = now;
        } else {
            if now.duration_since(group.last_move_sync) < Duration::from_millis(8) {
                return;
            }
            group.last_move_sync = now;
        }
        group.last_sync_frame_rect = frame_rect;

        let zones = group.compute_zones_with_pane_mins(body, dpi);
        let mut placements = Vec::with_capacity(group.panes.len());
        for z in &zones {
            let vis_rect = RectI::from_rectf(z.rect);
            if let Some(pane) = group.panes.get_mut(&z.zone_id) {
                pane.last_visible_rect = vis_rect;
                let outer_rect = visible_to_outer_rect(vis_rect, pane.insets);
                let outer_sz = (outer_rect.width(), outer_rect.height());
                if pane.has_applied_placement && outer_rect == pane.last_outer_rect {
                    continue;
                }
                let nosize =
                    !size_changed && pane.has_applied_placement && outer_sz == pane.last_outer_size;
                pane.last_outer_rect = outer_rect;
                pane.last_outer_size = outer_sz;
                pane.has_applied_placement = true;
                placements.push((pane.hwnd, outer_rect, nosize));
            } else if let Some(slot) = group.empty_slots.get_mut(&z.zone_id) {
                slot.update_bounds(vis_rect, dpi, self.theme);
            }
        }
        if !placements.is_empty() {
            reposition_panes(&placements);
        }
    }

    fn handle_splitter_drag(&mut self, group_id: u64, split_id: usize) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt).is_err() } {
            return;
        }
        let mut pressure_info = None;
        if let Some(group) = self.groups.get_mut(&group_id) {
            let body = group.frame.body_bounds_screen();
            let dpi = group.frame.dpi();
            let divs = group.compute_dividers_with_pane_mins(body, dpi);
            if let Some(d) = divs.into_iter().find(|x| x.split_id == split_id) {
                let (raw_ratio, axis_len) = match d.axis {
                    crate::core::layout::SplitAxis::Vertical => (
                        (pt.x as f32 - d.container.left) / d.container.width().max(1.0),
                        d.container.width().max(1.0),
                    ),
                    crate::core::layout::SplitAxis::Horizontal => (
                        (pt.y as f32 - d.container.top) / d.container.height().max(1.0),
                        d.container.height().max(1.0),
                    ),
                };

                let (raw_overshoot, first_squeezed) = if raw_ratio < d.min_ratio {
                    (((d.min_ratio - raw_ratio) * axis_len).round() as i32, true)
                } else if raw_ratio > d.max_ratio {
                    (((raw_ratio - d.max_ratio) * axis_len).round() as i32, false)
                } else {
                    (0, true)
                };
                let overshoot_px = (raw_overshoot - 6).max(0);

                if group.layout.set_split_ratio(split_id, raw_ratio, d.min_ratio, d.max_ratio) {
                    // 0ms immediate update of splitters along the cursor
                    group.update_splitter_positions(body, dpi, self.theme);

                    let now = Instant::now();
                    if now.duration_since(group.last_resize_sync) >= Duration::from_millis(12) {
                        group.last_resize_sync = now;
                        let zones = group.compute_zones_with_pane_mins(body, dpi);
                        let mut placements = Vec::with_capacity(group.panes.len());
                        for z in &zones {
                            let vis_rect = RectI::from_rectf(z.rect);
                            if let Some(pane) = group.panes.get_mut(&z.zone_id) {
                                pane.last_visible_rect = vis_rect;
                                let outer_rect = visible_to_outer_rect(vis_rect, pane.insets);
                                if pane.has_applied_placement && outer_rect == pane.last_outer_rect {
                                    continue;
                                }
                                pane.last_outer_rect = outer_rect;
                                pane.last_outer_size = (outer_rect.width(), outer_rect.height());
                                pane.has_applied_placement = true;
                                placements.push((pane.hwnd, outer_rect, false));
                            } else if let Some(slot) = group.empty_slots.get_mut(&z.zone_id) {
                                slot.update_bounds(vis_rect, dpi, self.theme);
                            }
                        }
                        if !placements.is_empty() {
                            reposition_panes(&placements);
                        }
                    }
                }

                let fb = group.frame.client_bounds_screen();
                let mut rects = Vec::new();
                if overshoot_px > 0 {
                    if let Some((first_z, second_z)) = group.layout.split_side_zones(split_id) {
                        let side = if first_squeezed { first_z } else { second_z };
                        for z in side {
                            if let Some(p) = group.panes.get(&z) {
                                rects.push(p.last_visible_rect);
                            }
                        }
                    }
                    if rects.is_empty() {
                        rects.push(fb);
                    }
                }
                pressure_info = Some((
                    fb,
                    rects,
                    overshoot_px,
                    dpi,
                    group.frame.hwnd(),
                    group.pane_and_slot_hwnds(),
                    group.active_top_hwnd(),
                    group.overlay_hwnds(),
                    group.always_on_top,
                ));
            }
        }
        if let Some((fb, rects, overshoot_px, dpi, f_hwnd, p_hwnds, act_hwnd, ov_hwnds, aot)) =
            pressure_info
        {
            if overshoot_px > 0 {
                let ctrl = self.ctrl_hwnd;
                if let Some(lb) = self.ensure_limit_border() {
                    lb.set_pressure(fb, rects, overshoot_px, dpi, ctrl);
                    let lb_hwnd = lb.hwnd();
                    restack_group_zorder(
                        f_hwnd,
                        &p_hwnds,
                        act_hwnd,
                        &ov_hwnds,
                        Some(lb_hwnd),
                        aot,
                        true,
                    );
                }
            } else if let Some(ref mut lb) = self.limit_border {
                lb.set_pressure(fb, rects, 0, dpi, self.ctrl_hwnd);
            }
        }
    }

    fn pending_zones_for_group(&self, group_id: u64) -> HashSet<usize> {
        let mut set = HashSet::new();
        for pw in &self.pending_launches {
            if pw.group_id == group_id {
                for p in &pw.pending {
                    set.insert(p.zone_id);
                }
            }
        }
        set
    }

    fn sync_empty_slots_for_group(&self, group: &mut FusedGroup) {
        let Some(ref ctx) = self.ctx else {
            return;
        };
        let valid_zones = group.layout.zone_ids();
        let pending_zones = self.pending_zones_for_group(group.id);
        group.empty_slots.retain(|z, _| {
            !group.panes.contains_key(z) && !pending_zones.contains(z) && valid_zones.contains(z)
        });
        let empty: Vec<usize> = group
            .empty_zones_ordered()
            .into_iter()
            .filter(|z| !pending_zones.contains(z))
            .collect();
        if empty.is_empty() {
            return;
        }
        let mut exclude = self.candidate_exclude_hwnds();
        exclude.push(group.frame.hwnd());
        exclude.extend(group.pane_and_slot_hwnds());
        exclude.extend(group.all_overlay_hwnds());
        let candidates = enumerate_eligible_windows(&exclude);

        let body = group.frame.body_bounds_screen();
        let dpi = group.frame.dpi();
        let zones = group.compute_zones_with_pane_mins(body, dpi);
        for z in empty {
            let Some(zr) = zones.iter().find(|x| x.zone_id == z) else {
                continue;
            };
            let vis_rect = RectI::from_rectf(zr.rect);
            if let Some(slot) = group.empty_slots.get_mut(&z) {
                slot.update_bounds(vis_rect, dpi, self.theme);
                slot.refresh_candidates(candidates.clone());
            } else if let Ok(overlay) = SnapAssistOverlay::show(
                ctx.clone(),
                group.id,
                z,
                vis_rect,
                dpi,
                self.theme,
                candidates.clone(),
            ) {
                group.empty_slots.insert(z, overlay);
            }
        }
    }

    fn refresh_all_empty_slots(&mut self) {
        if !self.groups.values().any(|g| !g.empty_slots.is_empty()) {
            return;
        }
        let exclude = self.candidate_exclude_hwnds();
        let candidates = enumerate_eligible_windows(&exclude);
        for g in self.groups.values_mut() {
            for slot in g.empty_slots.values_mut() {
                slot.refresh_candidates(candidates.clone());
            }
        }
    }

    fn refresh_group_icon(&self, group: &mut FusedGroup) {
        Self::refresh_group_icon_with_theme(self.theme, group);
    }

    fn refresh_group_icon_with_theme(theme: ThemeColors, group: &mut FusedGroup) {
        let mut ordered = Vec::with_capacity(group.panes.len().min(4));
        for z in group.layout.zone_ids() {
            if let Some(p) = group.panes.get(&z) {
                ordered.push((p.hwnd, p.snapshot.pid));
            }
        }
        let icons = build_group_taskbar_icons(
            &ordered,
            &group.layout_template_id,
            theme.dark_mode,
            theme.accent,
        );
        group.frame.set_taskbar_icons(icons);
    }

    fn save_group_workspace(&mut self, group_id: u64) {
        ensure_kwindow_file_association();

        let snapshot_data = self.groups.get(&group_id).map(|group| {
            let wa = group.frame.monitor_work_area();
            let bounds = group.frame.client_bounds_screen();
            let maximized = group.frame.is_maximized_native();
            let always_on_top = group.always_on_top;
            let suggested_name = group.composite_title();
            let mut panes = Vec::with_capacity(group.panes.len());
            for z in group.layout.zone_ids() {
                if let Some(p) = group.panes.get(&z) {
                    panes.push(capture_pane_spec(z, p.hwnd, p.snapshot.pid, &p.title));
                }
            }
            (
                suggested_name,
                WorkspaceConfig {
                    version: WORKSPACE_SCHEMA_VERSION,
                    name: String::new(),
                    layout_template_id: group.layout_template_id.clone(),
                    layout: group.layout.clone(),
                    frame: SavedFramePlacement::from_bounds(bounds, wa, maximized, always_on_top),
                    panes,
                },
            )
        });

        let Some((suggested_name, mut cfg)) = snapshot_data else {
            return;
        };

        if let Some(path) = show_save_workspace_dialog(&suggested_name) {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&suggested_name)
                .to_string();
            cfg.name = if stem.trim().is_empty() {
                suggested_name
            } else {
                stem
            };
            if let Err(e) = cfg.save_to_path(&path) {
                log_runtime_msg(
                    "WorkspaceConfig::save_to_path",
                    &format!("{} => {e}", path.display()),
                );
            }
        }

        if let Some(mut group) = self.groups.remove(&group_id) {
            self.layout_and_stack_group(&mut group, false);
            self.groups.insert(group_id, group);
        }
    }

    pub fn open_workspace_file(&mut self, path: &Path) {
        let cfg = match WorkspaceConfig::load_from_path(path) {
            Ok(c) => c,
            Err(e) => {
                log_runtime_msg(
                    "WorkspaceConfig::load_from_path",
                    &format!("{} => {e}", path.display()),
                );
                return;
            }
        };

        ensure_kwindow_file_association();

        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        let (_, work_area, mon_dpi) = monitor_info_at_point(pt);
        let bounds = cfg.frame.to_bounds(work_area);

        unsafe {
            let _ = KillTimer(Some(self.ctrl_hwnd), IDLE_CLEANUP_TIMER_ID);
        }
        self.ensure_taskbar();
        let Some(ctx) = self.ensure_ctx() else {
            return;
        };

        let mut pre_existing: HashSet<isize> = enumerate_eligible_windows(&[])
            .into_iter()
            .map(|c| c.hwnd.0 as isize)
            .collect();
        for h in self.candidate_exclude_hwnds() {
            pre_existing.insert(h.0 as isize);
        }

        let group_id = self.next_group_id;
        self.next_group_id += 1;

        let initial_title = if cfg.name.trim().is_empty() {
            "Fused Workspace".to_string()
        } else {
            cfg.name.clone()
        };
        let Ok(frame) = GroupFrameWindow::new(
            ctx,
            group_id,
            bounds,
            mon_dpi,
            self.theme,
            initial_title,
        ) else {
            return;
        };

        let mut edge_strips = Vec::with_capacity(3);
        for side in [
            ResizeEdgeSide::Left,
            ResizeEdgeSide::Right,
            ResizeEdgeSide::Bottom,
        ] {
            if let Ok(edge) = ResizeEdgeWindow::new(frame.hwnd(), side, mon_dpi) {
                edge_strips.push(edge);
            }
        }

        let valid_zones: HashSet<usize> = cfg.layout.zone_ids().into_iter().collect();
        let mut group = FusedGroup {
            id: group_id,
            frame,
            layout: cfg.layout,
            layout_template_id: cfg.layout_template_id,
            panes: HashMap::new(),
            empty_slots: HashMap::new(),
            splitters: Vec::new(),
            edge_strips,
            active_zone: None,
            always_on_top: cfg.frame.always_on_top,
            last_sync_frame_rect: RectI::default(),
            last_move_sync: Instant::now(),
            last_resize_sync: Instant::now(),
            pending_close_until: None,
        };

        let now = Instant::now();
        let mut seen_zones = HashSet::new();
        let mut pending = Vec::new();
        let mut last_explorer_spawn: Option<Instant> = None;

        for pane in cfg.panes {
            if !valid_zones.contains(&pane.zone_id) || !seen_zones.insert(pane.zone_id) {
                continue;
            }
            if pane.kind == PaneLaunchKind::Explorer && last_explorer_spawn.is_some() {
                // Stagger secondary Explorer launches by 350ms so Windows creates distinct windows reliably.
                pending.push(PendingPaneLaunch {
                    zone_id: pane.zone_id,
                    spec: pane,
                    handle: None,
                    launched_at: None,
                    added_at: now,
                });
            } else {
                if pane.kind == PaneLaunchKind::Explorer {
                    last_explorer_spawn = Some(now);
                }
                let handle = launch_saved_pane(&pane);
                pending.push(PendingPaneLaunch {
                    zone_id: pane.zone_id,
                    spec: pane,
                    handle: Some(handle),
                    launched_at: Some(now),
                    added_at: now,
                });
            }
        }

        if !pending.is_empty() {
            self.pending_launches.push(PendingWorkspaceLaunch {
                group_id,
                pre_existing,
                claimed: HashSet::new(),
                pending,
                last_explorer_spawn,
            });
            unsafe {
                let _ = SetTimer(Some(self.ctrl_hwnd), WORKSPACE_LAUNCH_TIMER_ID, 150, None);
            }
        }

        let frame_hwnd = group.frame.hwnd();
        self.sync_empty_slots_for_group(&mut group);
        self.layout_and_stack_group(&mut group, true);
        self.groups.insert(group_id, group);

        if cfg.frame.maximized {
            unsafe {
                let _ = ShowWindow(frame_hwnd, SW_MAXIMIZE);
            }
            if let Some(mut g) = self.groups.remove(&group_id) {
                self.layout_and_stack_group(&mut g, false);
                self.groups.insert(group_id, g);
            }
        }
    }

    fn poll_pending_workspace_launches(&mut self) {
        let now = Instant::now();
        self.pending_launches
            .retain(|pw| self.groups.contains_key(&pw.group_id));
        if self.pending_launches.is_empty() {
            unsafe {
                let _ = KillTimer(Some(self.ctrl_hwnd), WORKSPACE_LAUNCH_TIMER_ID);
            }
            return;
        }

        // Launch any staggered Explorer windows at 350ms intervals.
        for pw in &mut self.pending_launches {
            for p in &mut pw.pending {
                if p.handle.is_none() && p.spec.kind == PaneLaunchKind::Explorer {
                    let ready = pw
                        .last_explorer_spawn
                        .map(|t| now.duration_since(t) >= Duration::from_millis(350))
                        .unwrap_or(true);
                    if ready {
                        p.handle = Some(launch_saved_pane(&p.spec));
                        p.launched_at = Some(now);
                        pw.last_explorer_spawn = Some(now);
                        break;
                    }
                }
            }
        }

        let exclude = self.candidate_exclude_hwnds();
        let candidates = enumerate_eligible_windows(&exclude);

        let mut candidate_pids = HashMap::<isize, u32>::with_capacity(candidates.len());
        let mut candidate_aumids = HashMap::<isize, Option<String>>::new();
        for c in &candidates {
            let mut pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(c.hwnd, Some(&mut pid));
            }
            candidate_pids.insert(c.hwnd.0 as isize, pid);
        }

        let mut resolved: Vec<(u64, Vec<(usize, HWND)>, bool)> = Vec::new();
        let mut finished_groups: HashSet<u64> = HashSet::new();

        for pw in &mut self.pending_launches {
            let mut group_matches = Vec::new();
            let mut had_timeout = false;
            let mut remaining = Vec::with_capacity(pw.pending.len());

            for mut p in pw.pending.drain(..) {
                let age = now.duration_since(p.added_at);
                if p.handle.is_none() {
                    if age >= Duration::from_secs(15) {
                        had_timeout = true;
                    } else {
                        remaining.push(p);
                    }
                    continue;
                }

                let launched_elapsed = p
                    .launched_at
                    .map(|t| now.duration_since(t))
                    .unwrap_or(age);
                let exited = p.handle.as_mut().map(|h| h.has_exited()).unwrap_or(false);
                let spawned_pid = p.handle.as_ref().and_then(|h| h.spawned_pid);

                let mut matched_hwnd: Option<HWND> = None;

                // Tier 1: brand-new window matching spawned PID directly (non-Explorer)
                if p.spec.kind != PaneLaunchKind::Explorer {
                    if let Some(spid) = spawned_pid {
                        matched_hwnd = candidates
                            .iter()
                            .find(|c| {
                                let key = c.hwnd.0 as isize;
                                c.accessible
                                    && !pw.pre_existing.contains(&key)
                                    && !pw.claimed.contains(&key)
                                    && candidate_pids.get(&key).copied() == Some(spid)
                            })
                            .map(|c| c.hwnd);
                    }
                }

                // Tier 2: brand-new unclaimed window matching app identity
                if matched_hwnd.is_none() {
                    let is_unclaimed_new = |c: &&crate::sys::elevation::WindowCandidate| -> bool {
                        let key = c.hwnd.0 as isize;
                        c.accessible && !pw.pre_existing.contains(&key) && !pw.claimed.contains(&key)
                    };

                    matched_hwnd = match p.spec.kind {
                        PaneLaunchKind::Explorer => {
                            let new_explorers: Vec<_> = candidates
                                .iter()
                                .filter(|c| is_unclaimed_new(c) && c.class_name == "CabinetWClass")
                                .collect();
                            if let Some(ref wanted_dir) = p.spec.explorer_path {
                                new_explorers
                                    .iter()
                                    .find(|c| {
                                        capture_explorer_folder_path(c.hwnd)
                                            .map(|cur| paths_roughly_equal(&cur, wanted_dir))
                                            .unwrap_or(false)
                                    })
                                    .map(|c| c.hwnd)
                                    .or_else(|| {
                                        if launched_elapsed >= Duration::from_millis(450) {
                                            new_explorers.first().map(|c| c.hwnd)
                                        } else {
                                            None
                                        }
                                    })
                            } else {
                                new_explorers.first().map(|c| c.hwnd)
                            }
                        }
                        PaneLaunchKind::Terminal => candidates
                            .iter()
                            .find(|c| {
                                is_unclaimed_new(c)
                                    && (c.class_name == "CASCADIA_HOSTING_WINDOW_CLASS"
                                        || c.exe_name.eq_ignore_ascii_case("windowsterminal.exe"))
                            })
                            .map(|c| c.hwnd),
                        PaneLaunchKind::AppPackage => {
                            if let Some(ref target_aumid) = p.spec.aumid {
                                candidates
                                    .iter()
                                    .find(|c| {
                                        if !is_unclaimed_new(c) {
                                            return false;
                                        }
                                        let key = c.hwnd.0 as isize;
                                        let aumid_opt = candidate_aumids
                                            .entry(key)
                                            .or_insert_with(|| get_window_aumid(c.hwnd));
                                        aumid_opt.as_deref() == Some(target_aumid.as_str())
                                    })
                                    .map(|c| c.hwnd)
                            } else {
                                None
                            }
                            .or_else(|| {
                                candidates
                                    .iter()
                                    .find(|c| {
                                        is_unclaimed_new(c)
                                            && !p.spec.exe_name.is_empty()
                                            && c.exe_name.eq_ignore_ascii_case(&p.spec.exe_name)
                                    })
                                    .map(|c| c.hwnd)
                            })
                        }
                        PaneLaunchKind::Win32 => {
                            let new_exe: Vec<_> = candidates
                                .iter()
                                .filter(|c| {
                                    is_unclaimed_new(c)
                                        && !p.spec.exe_name.is_empty()
                                        && c.exe_name.eq_ignore_ascii_case(&p.spec.exe_name)
                                })
                                .collect();
                            new_exe
                                .iter()
                                .find(|c| c.class_name == p.spec.class_name)
                                .or_else(|| new_exe.first())
                                .map(|c| c.hwnd)
                        }
                    };
                }

                // Tier 3: single-instance Win32 / AppPackage adoption of existing unfused window
                if matched_hwnd.is_none()
                    && matches!(p.spec.kind, PaneLaunchKind::Win32 | PaneLaunchKind::AppPackage)
                    && (launched_elapsed >= Duration::from_millis(2200)
                        || (exited && launched_elapsed >= Duration::from_millis(1200)))
                {
                    matched_hwnd = candidates
                        .iter()
                        .find(|c| {
                            let key = c.hwnd.0 as isize;
                            if !c.accessible || pw.claimed.contains(&key) {
                                return false;
                            }
                            if let Some(ref target_aumid) = p.spec.aumid {
                                let aumid_opt = candidate_aumids
                                    .entry(key)
                                    .or_insert_with(|| get_window_aumid(c.hwnd));
                                if aumid_opt.as_deref() == Some(target_aumid.as_str()) {
                                    return true;
                                }
                            }
                            !p.spec.exe_name.is_empty()
                                && c.exe_name.eq_ignore_ascii_case(&p.spec.exe_name)
                                && c.class_name == p.spec.class_name
                        })
                        .map(|c| c.hwnd);
                }

                if let Some(hwnd) = matched_hwnd {
                    pw.claimed.insert(hwnd.0 as isize);
                    group_matches.push((p.zone_id, hwnd));
                } else if launched_elapsed >= Duration::from_secs(15) || age >= Duration::from_secs(18)
                {
                    had_timeout = true;
                } else {
                    remaining.push(p);
                }
            }

            pw.pending = remaining;
            if pw.pending.is_empty() {
                finished_groups.insert(pw.group_id);
            }
            if !group_matches.is_empty() || had_timeout {
                resolved.push((pw.group_id, group_matches, had_timeout));
            }
        }

        self.pending_launches
            .retain(|pw| !finished_groups.contains(&pw.group_id));
        if self.pending_launches.is_empty() {
            unsafe {
                let _ = KillTimer(Some(self.ctrl_hwnd), WORKSPACE_LAUNCH_TIMER_ID);
            }
        }

        for (group_id, matches, had_timeout) in resolved {
            let mut attached_any = false;
            if let Some(mut group) = self.groups.remove(&group_id) {
                for (zone_id, hwnd) in matches {
                    if !self.is_hwnd_fused(hwnd) && is_eligible_top_level_window(hwnd) {
                        group.empty_slots.remove(&zone_id);
                        if self.attach_pane_to_group(&mut group, zone_id, hwnd) {
                            if group.active_zone.is_none() {
                                group.active_zone = Some(zone_id);
                            }
                            attached_any = true;
                        }
                    }
                }
                if attached_any || had_timeout {
                    let title = group.composite_title();
                    group.frame.set_title(title);
                    self.refresh_group_icon(&mut group);
                    self.sync_empty_slots_for_group(&mut group);
                    self.layout_and_stack_group(&mut group, false);
                }
                self.groups.insert(group_id, group);
            }
            if attached_any {
                self.persist_journal();
            }
        }
    }

    fn apply_group_layout(&mut self, group_id: u64, template_id: &str) {
        let Some(mut group) = self.groups.remove(&group_id) else {
            return;
        };
        let wa = group.frame.monitor_work_area();
        let aspect = AspectClass::from_dimensions(wa.width(), wa.height());
        let Some(next_tmpl) = templates_for_aspect(aspect)
            .into_iter()
            .find(|t| t.id == template_id)
        else {
            self.groups.insert(group_id, group);
            return;
        };

        let old_order = group.layout.zone_ids();
        let active_hwnd = group.active_pane_hwnd();
        let mut ordered_panes = Vec::with_capacity(group.panes.len());
        for zid in old_order {
            if let Some(p) = group.panes.remove(&zid) {
                ordered_panes.push(p);
            }
        }
        for (_, p) in group.panes.drain() {
            ordered_panes.push(p);
        }

        let new_zones = next_tmpl.root.zone_ids();
        // If shrinking to fewer zones, ensure the active pane stays inside the group.
        if ordered_panes.len() > new_zones.len() {
            if let Some(act_h) = active_hwnd {
                if let Some(pos) = ordered_panes.iter().position(|p| p.hwnd == act_h) {
                    if pos >= new_zones.len() {
                        let p = ordered_panes.remove(pos);
                        ordered_panes.insert(0, p);
                    }
                }
            }
        }

        group.empty_slots.clear();
        let mut new_active = None;
        let mut iter = ordered_panes.into_iter();
        for new_z in &new_zones {
            if let Some(mut pane) = iter.next() {
                pane.has_applied_placement = false;
                if Some(pane.hwnd) == active_hwnd {
                    new_active = Some(*new_z);
                }
                group.panes.insert(*new_z, pane);
            }
        }
        // Cleanly unfuse any leftover panes that didn't fit the smaller layout.
        for pane in iter {
            restore_window_snapshot(&pane.snapshot, self.taskbar.as_ref(), None);
        }

        group.layout = next_tmpl.root;
        group.layout_template_id = next_tmpl.id.to_string();
        group.active_zone = new_active.or_else(|| group.panes.keys().next().copied());
        let title = group.composite_title();
        group.frame.set_title(title);
        self.refresh_group_icon(&mut group);
        self.sync_empty_slots_for_group(&mut group);
        self.layout_and_stack_group(&mut group, false);
        self.groups.insert(group_id, group);
        self.persist_journal();
    }

    fn swap_group_panes(&mut self, group_id: u64) {
        let Some(mut group) = self.groups.remove(&group_id) else {
            return;
        };
        let zones = group.layout.zone_ids();
        let n = zones.len();
        if n >= 2 {
            let active_hwnd = group.active_pane_hwnd();
            let mut old_panes = Vec::with_capacity(n);
            let mut old_slots = Vec::with_capacity(n);
            for &z in &zones {
                old_panes.push(group.panes.remove(&z));
                old_slots.push(group.empty_slots.remove(&z));
            }
            for i in 0..n {
                let dst = zones[(i + 1) % n];
                if let Some(mut pane) = old_panes[i].take() {
                    pane.has_applied_placement = false;
                    if Some(pane.hwnd) == active_hwnd {
                        group.active_zone = Some(dst);
                    }
                    group.panes.insert(dst, pane);
                }
                if let Some(mut slot) = old_slots[i].take() {
                    slot.set_zone_id(dst);
                    group.empty_slots.insert(dst, slot);
                }
            }
            let title = group.composite_title();
            group.frame.set_title(title);
            self.refresh_group_icon(&mut group);
            self.layout_and_stack_group(&mut group, false);
            self.persist_journal();
        }
        self.groups.insert(group_id, group);
    }

    fn replace_active_pane(&mut self, group_id: u64) {
        let Some(mut group) = self.groups.remove(&group_id) else {
            return;
        };
        let target_zone = group
            .active_zone
            .filter(|z| group.panes.contains_key(z))
            .or_else(|| group.panes.keys().next().copied());
        if let Some(z) = target_zone {
            if let Some(mut pane) = group.panes.remove(&z) {
                pane.snapshot.hidden_via_sw_hide = group.frame.is_minimized();
                restore_window_snapshot(
                    &pane.snapshot,
                    self.taskbar.as_ref(),
                    Some(pane.last_visible_rect),
                );
            }
            group.active_zone = group.panes.keys().next().copied().or(Some(z));
            let title = group.composite_title();
            group.frame.set_title(title);
            self.refresh_group_icon(&mut group);
            self.sync_empty_slots_for_group(&mut group);
            self.layout_and_stack_group(&mut group, false);
            self.persist_journal();
        }
        self.groups.insert(group_id, group);
    }

    fn remove_empty_slot(&mut self, group_id: u64, zone_id: usize) {
        let Some(mut group) = self.groups.remove(&group_id) else {
            return;
        };
        group.empty_slots.remove(&zone_id);
        let Some(next_layout) = group.layout.clone().remove_zone(zone_id) else {
            group.splitters.clear();
            group.edge_strips.clear();
            group.empty_slots.clear();
            drop(group.frame);
            self.persist_journal();
            self.schedule_idle_cleanup();
            return;
        };
        group.layout = next_layout;

        if group.panes.is_empty() && group.empty_zones_ordered().is_empty() {
            group.splitters.clear();
            group.edge_strips.clear();
            group.empty_slots.clear();
            drop(group.frame);
            self.persist_journal();
            self.schedule_idle_cleanup();
            return;
        }
        if group.panes.len() <= 1 && group.empty_zones_ordered().is_empty() {
            self.groups.insert(group_id, group);
            self.unfuse_group(group_id);
            return;
        }

        if group.active_zone == Some(zone_id) {
            group.active_zone = group.panes.keys().next().copied();
        }
        let title = group.composite_title();
        group.frame.set_title(title);
        self.refresh_group_icon(&mut group);
        self.sync_empty_slots_for_group(&mut group);
        self.layout_and_stack_group(&mut group, false);
        self.groups.insert(group_id, group);
        self.persist_journal();
    }

    fn unfuse_group(&mut self, group_id: u64) {
        self.clear_limit_border();
        self.active_layout_picker = None;
        let Some(mut group) = self.groups.remove(&group_id) else {
            return;
        };
        group.splitters.clear();
        group.edge_strips.clear();
        group.empty_slots.clear();
        let was_min = group.frame.is_minimized();
        for (_, mut pane) in group.panes.drain() {
            pane.snapshot.hidden_via_sw_hide = was_min;
            let keep_rect =
                if pane.last_visible_rect.width() > 100 && pane.last_visible_rect.height() > 80 {
                    Some(pane.last_visible_rect)
                } else {
                    None
                };
            restore_window_snapshot(&pane.snapshot, self.taskbar.as_ref(), keep_rect);
        }
        drop(group.frame);
        self.persist_journal();
        self.schedule_idle_cleanup();
    }

    fn unfuse_all(&mut self) {
        let ids: Vec<u64> = self.groups.keys().copied().collect();
        for id in ids {
            self.unfuse_group(id);
        }
    }

    fn detach_active_pane(&mut self, group_id: u64) {
        let Some(mut group) = self.groups.remove(&group_id) else {
            return;
        };
        let target_zone = group
            .active_zone
            .filter(|z| group.panes.contains_key(z))
            .or_else(|| group.panes.keys().next().copied());
        if let Some(z) = target_zone {
            group.empty_slots.remove(&z);
            if let Some(mut pane) = group.panes.remove(&z) {
                pane.snapshot.hidden_via_sw_hide = group.frame.is_minimized();
                restore_window_snapshot(
                    &pane.snapshot,
                    self.taskbar.as_ref(),
                    Some(pane.last_visible_rect),
                );
            }
            if let Some(next_layout) = group.layout.clone().remove_zone(z) {
                group.layout = next_layout;
            }
        }
        if group.panes.len() <= 1 && group.empty_zones_ordered().is_empty() {
            self.groups.insert(group_id, group);
            self.unfuse_group(group_id);
        } else {
            group.active_zone = group.panes.keys().next().copied();
            let title = group.composite_title();
            group.frame.set_title(title);
            self.refresh_group_icon(&mut group);
            self.sync_empty_slots_for_group(&mut group);
            self.layout_and_stack_group(&mut group, false);
            self.groups.insert(group_id, group);
            self.persist_journal();
        }
    }

    fn close_group_panes(&mut self, group_id: u64) {
        if let Some(group) = self.groups.get_mut(&group_id) {
            let hwnds = group.pane_hwnds();
            group.pending_close_until = Some(Instant::now() + Duration::from_millis(600));
            unsafe {
                for h in hwnds {
                    if IsWindow(Some(h)).as_bool() {
                        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
                if !self.closing_audit_active {
                    let _ = SetTimer(Some(self.ctrl_hwnd), CLOSE_AUDIT_TIMER_ID, 250, None);
                    self.closing_audit_active = true;
                }
            }
        }
    }

    fn audit_closing_groups(&mut self) {
        let ids: Vec<u64> = self.groups.keys().copied().collect();
        let mut any_pending = false;
        let now = Instant::now();

        for id in ids {
            let dead_zones: Vec<usize> = if let Some(g) = self.groups.get(&id) {
                g.panes
                    .iter()
                    .filter(|(_, p)| unsafe { !IsWindow(Some(p.hwnd)).as_bool() })
                    .map(|(z, _)| *z)
                    .collect()
            } else {
                continue;
            };
            for z in dead_zones {
                self.remove_dead_pane(id, z);
            }
            if let Some(g) = self.groups.get_mut(&id) {
                if let Some(until) = g.pending_close_until {
                    if now >= until {
                        g.pending_close_until = None;
                        if g.panes.len() <= 1 {
                            self.unfuse_group(id);
                        }
                    } else {
                        any_pending = true;
                    }
                }
            }
        }

        if !any_pending {
            unsafe {
                let _ = KillTimer(Some(self.ctrl_hwnd), CLOSE_AUDIT_TIMER_ID);
            }
            self.closing_audit_active = false;
        }
    }

    fn remove_dead_pane(&mut self, group_id: u64, zone_id: usize) {
        let Some(mut group) = self.groups.remove(&group_id) else {
            return;
        };
        group.panes.remove(&zone_id);
        if let Some(next_layout) = group.layout.clone().remove_zone(zone_id) {
            group.layout = next_layout;
        }
        if group.panes.is_empty() && group.empty_slots.is_empty() {
            group.splitters.clear();
            group.edge_strips.clear();
            drop(group.frame);
            self.persist_journal();
            self.schedule_idle_cleanup();
            return;
        }
        if group.panes.len() <= 1
            && group.empty_zones_ordered().is_empty()
            && group.pending_close_until.is_none()
        {
            self.groups.insert(group_id, group);
            self.unfuse_group(group_id);
            return;
        }
        group.active_zone = group.panes.keys().next().copied();
        let title = group.composite_title();
        group.frame.set_title(title);
        self.refresh_group_icon(&mut group);
        self.sync_empty_slots_for_group(&mut group);
        self.layout_and_stack_group(&mut group, false);
        self.groups.insert(group_id, group);
        self.persist_journal();
    }

    fn process_ui_events(&mut self) {
        for ev in drain_ui_events() {
            match ev {
                UiEvent::FrameBoundsChanged { group_id } => {
                    self.sync_group_bounds_fast(group_id, true);
                }
                UiEvent::FrameSizeMoveEnded { group_id } => {
                    self.clear_limit_border();
                    if let Some(mut group) = self.groups.remove(&group_id) {
                        let fb = group.frame.client_bounds_screen();
                        let center = POINT {
                            x: (fb.left + fb.right) / 2,
                            y: (fb.top + fb.bottom) / 2,
                        };
                        let (_, _, mon_dpi) = monitor_info_at_point(center);
                        group.frame.set_dpi(mon_dpi);
                        self.layout_and_stack_group(&mut group, false);
                        self.groups.insert(group_id, group);
                    }
                }
                UiEvent::FrameMinimized { group_id } => {
                    self.clear_limit_border();
                    if let Some(group) = self.groups.get(&group_id) {
                        hide_panes_for_minimize(
                            &group.pane_and_slot_hwnds(),
                            &group.all_overlay_hwnds(),
                        );
                    }
                    self.persist_journal();
                }
                UiEvent::FrameRestored { group_id } => {
                    if let Some(mut group) = self.groups.remove(&group_id) {
                        show_panes_on_restore(
                            &group.pane_and_slot_hwnds(),
                            &group.overlay_hwnds(),
                        );
                        self.layout_and_stack_group(&mut group, true);
                        if let Some(active) = group.active_pane_hwnd() {
                            activate_window_safely(active);
                        }
                        restack_group_zorder(
                            group.frame.hwnd(),
                            &group.pane_and_slot_hwnds(),
                            group.active_top_hwnd(),
                            &group.overlay_hwnds(),
                            None,
                            group.always_on_top,
                            true,
                        );
                        self.groups.insert(group_id, group);
                    }
                    self.persist_journal();
                }
                UiEvent::FrameActivated { group_id } => {
                    if !is_restacking() {
                        if let Some(group) = self.groups.get(&group_id) {
                            if !group.frame.is_minimized() {
                                restack_group_zorder(
                                    group.frame.hwnd(),
                                    &group.pane_and_slot_hwnds(),
                                    group.active_top_hwnd(),
                                    &group.overlay_hwnds(),
                                    None,
                                    group.always_on_top,
                                    true,
                                );
                            }
                        }
                    }
                }
                UiEvent::FrameDpiChanged {
                    group_id,
                    suggested,
                } => {
                    if let Some(mut group) = self.groups.remove(&group_id) {
                        group.frame.set_bounds(suggested);
                        self.layout_and_stack_group(&mut group, false);
                        self.groups.insert(group_id, group);
                    }
                }
                UiEvent::ResizeLimitPressure {
                    group_id,
                    overshoot_x,
                    overshoot_y,
                } => {
                    let overshoot = overshoot_x.max(overshoot_y);
                    let info = self.groups.get(&group_id).map(|group| {
                        let fb = group.frame.client_bounds_screen();
                        let dpi = group.frame.dpi();
                        let mut rects = Vec::new();
                        if overshoot > 0 {
                            for p in group.panes.values() {
                                let hit_x = overshoot_x > 0
                                    && p.last_visible_rect.width() <= p.min_visible_w + 16;
                                let hit_y = overshoot_y > 0
                                    && p.last_visible_rect.height() <= p.min_visible_h + 16;
                                if hit_x || hit_y {
                                    rects.push(p.last_visible_rect);
                                }
                            }
                            if rects.is_empty() {
                                rects.push(fb);
                            }
                        }
                        (
                            fb,
                            dpi,
                            rects,
                            group.frame.hwnd(),
                            group.pane_and_slot_hwnds(),
                            group.active_top_hwnd(),
                            group.overlay_hwnds(),
                            group.always_on_top,
                        )
                    });
                    if let Some((fb, dpi, rects, f_hwnd, p_hwnds, act_hwnd, ov_hwnds, aot)) = info {
                        if overshoot <= 0 {
                            if let Some(ref mut lb) = self.limit_border {
                                lb.set_pressure(fb, Vec::new(), 0, dpi, self.ctrl_hwnd);
                            }
                        } else {
                            let ctrl = self.ctrl_hwnd;
                            if let Some(lb) = self.ensure_limit_border() {
                                lb.set_pressure(fb, rects, overshoot, dpi, ctrl);
                                let lb_hwnd = lb.hwnd();
                                restack_group_zorder(
                                    f_hwnd,
                                    &p_hwnds,
                                    act_hwnd,
                                    &ov_hwnds,
                                    Some(lb_hwnd),
                                    aot,
                                    true,
                                );
                            }
                        }
                    }
                }
                UiEvent::OpenGroupMenu {
                    group_id,
                    anchor_x,
                    anchor_y,
                } => {
                    self.active_menu = None;
                    self.active_layout_picker = None;
                    let menu_info = self
                        .groups
                        .get(&group_id)
                        .map(|g| (g.frame.dpi(), g.always_on_top));
                    if let Some((dpi, aot)) = menu_info {
                        if let Some(ctx) = self.ensure_ctx() {
                            if let Ok(popup) = GroupMenuPopup::show(
                                ctx,
                                group_id,
                                anchor_x,
                                anchor_y,
                                dpi,
                                self.theme,
                                aot,
                            ) {
                                self.active_menu = Some(popup);
                            }
                        }
                    }
                }
                UiEvent::UnfuseGroup { group_id } => {
                    self.unfuse_group(group_id);
                }
                UiEvent::CloseGroup { group_id } => {
                    self.close_group_panes(group_id);
                }
                UiEvent::SplitterDragEnd { group_id } => {
                    self.clear_limit_border();
                    if let Some(mut group) = self.groups.remove(&group_id) {
                        self.layout_and_stack_group(&mut group, false);
                        self.groups.insert(group_id, group);
                    }
                }
                UiEvent::MenuAction { group_id, action } => {
                    self.active_menu = None;
                    match action {
                        GroupMenuAction::OpenLayoutPicker => {
                            self.active_layout_picker = None;
                            let picker_info = self.groups.get(&group_id).map(|group| {
                                let wa = group.frame.monitor_work_area();
                                let aspect = AspectClass::from_dimensions(wa.width(), wa.height());
                                let templates = templates_for_aspect(aspect);
                                let (ax, ay) = group.frame.group_menu_anchor_screen();
                                let dpi = group.frame.dpi();
                                (templates, ax, ay, dpi, group.layout_template_id.clone())
                            });
                            if let Some((templates, ax, ay, dpi, active_id)) = picker_info {
                                if let Some(ctx) = self.ensure_ctx() {
                                    if let Ok(picker) = LayoutPickerPopup::show(
                                        ctx,
                                        group_id,
                                        ax,
                                        ay,
                                        dpi,
                                        self.theme,
                                        templates,
                                        &active_id,
                                    ) {
                                        self.active_layout_picker = Some(picker);
                                    }
                                }
                            }
                        }
                        GroupMenuAction::SaveWorkspace => self.save_group_workspace(group_id),
                        GroupMenuAction::SwapPanes => self.swap_group_panes(group_id),
                        GroupMenuAction::ReplaceActivePane => self.replace_active_pane(group_id),
                        GroupMenuAction::DetachActivePane => self.detach_active_pane(group_id),
                        GroupMenuAction::ToggleAlwaysOnTop => {
                            if let Some(mut group) = self.groups.remove(&group_id) {
                                group.always_on_top = !group.always_on_top;
                                self.layout_and_stack_group(&mut group, false);
                                self.groups.insert(group_id, group);
                            }
                        }
                        GroupMenuAction::UnfuseGroup => self.unfuse_group(group_id),
                        GroupMenuAction::CloseAllPanes => self.close_group_panes(group_id),
                    }
                }
                UiEvent::SelectLayout {
                    group_id,
                    template_id,
                } => {
                    self.active_layout_picker = None;
                    self.apply_group_layout(group_id, &template_id);
                }
            }
        }
    }

    fn process_assist_events(&mut self) {
        for ev in drain_assist_events() {
            match ev {
                SnapAssistEvent::SelectedWindow {
                    group_id,
                    zone_id,
                    hwnd,
                } => {
                    if !is_eligible_top_level_window(hwnd) || self.is_hwnd_fused(hwnd) {
                        self.refresh_all_empty_slots();
                        continue;
                    }
                    let attached = if let Some(mut group) = self.groups.remove(&group_id) {
                        group.empty_slots.remove(&zone_id);
                        let ok = self.attach_pane_to_group(&mut group, zone_id, hwnd);
                        if ok {
                            group.active_zone = Some(zone_id);
                            let title = group.composite_title();
                            group.frame.set_title(title);
                            self.refresh_group_icon(&mut group);
                        }
                        self.sync_empty_slots_for_group(&mut group);
                        self.layout_and_stack_group(&mut group, false);
                        self.groups.insert(group_id, group);
                        ok
                    } else {
                        false
                    };
                    if attached {
                        activate_window_safely(hwnd);
                        self.persist_journal();
                    }
                    self.refresh_all_empty_slots();
                }
                SnapAssistEvent::RefreshSlot { group_id } => {
                    if let Some(mut group) = self.groups.remove(&group_id) {
                        self.sync_empty_slots_for_group(&mut group);
                        self.groups.insert(group_id, group);
                    }
                }
                SnapAssistEvent::RemoveSlot { group_id, zone_id } => {
                    self.remove_empty_slot(group_id, zone_id);
                }
                SnapAssistEvent::SlotActivated { group_id } => {
                    if !is_restacking() {
                        if let Some(group) = self.groups.get(&group_id) {
                            if !group.frame.is_minimized() {
                                restack_group_zorder(
                                    group.frame.hwnd(),
                                    &group.pane_and_slot_hwnds(),
                                    group.active_top_hwnd(),
                                    &group.overlay_hwnds(),
                                    None,
                                    group.always_on_top,
                                    true,
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    fn set_desk_retry_timer(&self, armed: bool) {
        unsafe {
            if armed {
                let _ = SetTimer(
                    Some(self.ctrl_hwnd),
                    DESK_RETRY_TIMER_ID,
                    DESK_RETRY_INTERVAL_MS,
                    None,
                );
            } else {
                let _ = KillTimer(Some(self.ctrl_hwnd), DESK_RETRY_TIMER_ID);
            }
        }
    }

    fn set_bridge_guard_timer(&self, armed: bool) {
        unsafe {
            if armed {
                let _ = SetTimer(
                    Some(self.ctrl_hwnd),
                    BRIDGE_GUARD_TIMER_ID,
                    BRIDGE_GUARD_INTERVAL_MS,
                    None,
                );
            } else {
                let _ = KillTimer(Some(self.ctrl_hwnd), BRIDGE_GUARD_TIMER_ID);
            }
        }
    }

    fn sync_tray_visibility(&mut self) {
        if self.config.show_tray_icon {
            if self.tray.is_none() {
                let status = TrayStatus {
                    bridge_enabled: self.config.cursor_bridge.enabled,
                    paused_fullscreen: self.cursor_bridge.is_paused_fullscreen(),
                    profile_label: self.desk.tray_profile_label(),
                };
                self.tray = Some(TrayIcon::new(self.ctrl_hwnd, status));
            } else {
                self.refresh_tray_status();
            }
        } else if let Some(mut tray) = self.tray.take() {
            tray.remove();
        }
    }

    fn refresh_tray_status(&mut self) {
        let status = TrayStatus {
            bridge_enabled: self.config.cursor_bridge.enabled,
            paused_fullscreen: self.cursor_bridge.is_paused_fullscreen(),
            profile_label: self.desk.tray_profile_label(),
        };
        if let Some(ref mut tray) = self.tray {
            tray.update_status(status);
        }
    }

    fn build_configurator_state(&self) -> ConfiguratorState {
        let cb = &self.config.cursor_bridge;
        let (status_kind, status_text, show_inline_calibrate) = if !cb.enabled {
            (StatusPillKind::Off, "Off".to_string(), false)
        } else {
            match self.desk.status() {
                DeskStatus::Missing(_) => (
                    StatusPillKind::Missing,
                    "No desk.v1.json found".to_string(),
                    true,
                ),
                DeskStatus::InvalidSchema(_) | DeskStatus::ParseError(_) => (
                    StatusPillKind::Missing,
                    "Invalid desk.v1.json".to_string(),
                    true,
                ),
                DeskStatus::UnmatchedTopology {
                    matched_count,
                    total_profile_count,
                    ..
                } => (
                    StatusPillKind::Mismatch,
                    format!("Topology mismatch ({matched_count}/{total_profile_count} matched)"),
                    true,
                ),
                DeskStatus::Ready(snap) => {
                    if self.cursor_bridge.is_paused_fullscreen() {
                        (
                            StatusPillKind::Paused,
                            "Paused \u{00B7} Fullscreen app".to_string(),
                            false,
                        )
                    } else {
                        let total = snap.total_live_displays.max(snap.matched_displays.len());
                        (
                            StatusPillKind::Active,
                            format!(
                                "Active \u{00B7} {} ({}/{} displays)",
                                snap.profile_name,
                                snap.matched_displays.len(),
                                total
                            ),
                            false,
                        )
                    }
                }
            }
        };

        ConfiguratorState {
            status_kind,
            status_text,
            show_inline_calibrate,
            bridge_enabled: cb.enabled,
            max_edge_gap_mm: cb.max_edge_gap_mm,
            raycast_fallback: cb.raycast_fallback,
            raycast_max_angle_deg: cb.raycast_max_angle_deg,
            corner_deadzone_px: cb.corner_deadzone_px,
            pause_in_fullscreen: cb.pause_in_fullscreen,
            bridge_while_dragging: cb.bridge_while_dragging,
            start_with_windows: self.start_with_windows_cached,
            show_tray_icon: self.config.show_tray_icon,
            shortcuts_added: shortcuts_status().both_exist(),
            status_notice: self.configurator_notice.clone(),
        }
    }

    fn refresh_open_configurator(&mut self) {
        if self.active_configurator.is_some() {
            let state = self.build_configurator_state();
            if let Some(ref mut popup) = self.active_configurator {
                popup.update_state(state);
            }
        }
    }

    fn close_configurator(&mut self) {
        if self.active_configurator.take().is_some() {
            self.last_configurator_dismissed = Some(Instant::now());
            self.configurator_notice = None;
            if let Some(ref c) = self.ctx {
                c.trim();
            }
            if self.groups.is_empty() {
                self.schedule_idle_cleanup();
            }
        }
    }

    fn open_or_focus_configurator(&mut self) {
        if let Some(ref popup) = self.active_configurator {
            popup.focus();
            return;
        }
        let Some(ctx) = self.ensure_ctx() else {
            return;
        };
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        self.start_with_windows_cached = is_start_with_windows_enabled();
        let state = self.build_configurator_state();
        match ConfiguratorPopup::show(ctx, pt, self.theme, state) {
            Ok(popup) => {
                self.active_configurator = Some(popup);
            }
            Err(e) => {
                log_runtime_error("ConfiguratorPopup::show", &e);
            }
        }
    }

    fn toggle_configurator(&mut self) {
        if self.active_configurator.is_some() {
            self.close_configurator();
            return;
        }
        if let Some(dismissed_at) = self.last_configurator_dismissed {
            if dismissed_at.elapsed() < Duration::from_millis(250) {
                return;
            }
        }
        self.open_or_focus_configurator();
    }

    pub fn show_configurator_on_startup(&mut self) {
        self.open_or_focus_configurator();
    }

    fn on_show_configurator(&mut self) {
        self.open_or_focus_configurator();
    }

    fn sync_bridge_to_desk(&mut self) {
        self.cursor_bridge.update_snapshot(self.desk.active_snapshot());
        self.set_bridge_guard_timer(self.cursor_bridge.wants_guard_timer());
        self.refresh_tray_status();
        self.refresh_open_configurator();
    }

    fn on_desk_updated(&mut self) {
        let need_retry = self.desk.reload_from_disk();
        self.set_desk_retry_timer(need_retry);
        self.sync_bridge_to_desk();
    }

    fn on_display_topology_changed(&mut self) {
        let need_retry = self.desk.rematch_live_displays(true);
        self.set_desk_retry_timer(need_retry);
        self.sync_bridge_to_desk();
    }

    fn on_desk_retry_timer(&mut self) {
        let still_armed = self.desk.run_enum_retry_step();
        self.set_desk_retry_timer(still_armed);
        self.sync_bridge_to_desk();
    }

    fn on_bridge_foreground_check(&mut self) {
        if self.cursor_bridge.on_foreground_changed() {
            self.refresh_tray_status();
            self.refresh_open_configurator();
        }
    }

    fn on_bridge_rescue_hotkey(&mut self) {
        self.cursor_bridge.on_rescue_hotkey_triggered();
        self.config.cursor_bridge.enabled = false;
        if let Err(err) = self.config.save() {
            log_runtime_msg("config", &format!("Failed to save config.json: {err}"));
        }
        self.set_bridge_guard_timer(false);
        self.refresh_tray_status();
        self.refresh_open_configurator();
        log_runtime_msg(
            "cursor_bridge",
            "Emergency rescue hotkey (Ctrl+Alt+Shift+M) disabled 3D Cursor Bridge.",
        );
    }

    fn persist_bridge_config(&mut self) {
        if let Err(err) = self.config.save() {
            log_runtime_msg("config", &format!("Failed to save config.json: {err}"));
        }
        self.cursor_bridge.update_config(&self.config.cursor_bridge);
        self.set_bridge_guard_timer(self.cursor_bridge.wants_guard_timer());
        self.refresh_tray_status();
        self.refresh_open_configurator();
    }

    fn try_launch_calibrate(&mut self) {
        let override_path = self.config.cursor_bridge.kerkenez_desk_exe_override.as_deref();
        if launch_kerkenez_desk_calibrate(override_path) {
            self.configurator_notice = None;
        } else {
            log_runtime_msg(
                "tray",
                "Unable to locate or launch KerkenezDesk.exe --mode photo.",
            );
            self.configurator_notice = Some("KerkenezDesk.exe not found".to_string());
        }
        self.refresh_open_configurator();
    }

    fn process_configurator_events(&mut self) {
        for ev in drain_configurator_events() {
            match ev {
                ConfiguratorEvent::Closed => {
                    self.close_configurator();
                }
                ConfiguratorEvent::ToggleBridge => {
                    self.config.cursor_bridge.enabled = !self.config.cursor_bridge.enabled;
                    self.persist_bridge_config();
                }
                ConfiguratorEvent::AdjustMaxEdgeGapMm(delta) => {
                    let next = (self.config.cursor_bridge.max_edge_gap_mm + delta).clamp(10.0, 250.0);
                    self.config.cursor_bridge.max_edge_gap_mm = next;
                    self.persist_bridge_config();
                }
                ConfiguratorEvent::ToggleRaycastFallback => {
                    self.config.cursor_bridge.raycast_fallback =
                        !self.config.cursor_bridge.raycast_fallback;
                    self.persist_bridge_config();
                }
                ConfiguratorEvent::AdjustRaycastMaxAngleDeg(delta) => {
                    let next =
                        (self.config.cursor_bridge.raycast_max_angle_deg + delta).clamp(10.0, 60.0);
                    self.config.cursor_bridge.raycast_max_angle_deg = next;
                    self.persist_bridge_config();
                }
                ConfiguratorEvent::AdjustCornerDeadzonePx(delta) => {
                    let next =
                        (self.config.cursor_bridge.corner_deadzone_px + delta).clamp(0, 80);
                    self.config.cursor_bridge.corner_deadzone_px = next;
                    self.persist_bridge_config();
                }
                ConfiguratorEvent::TogglePauseInFullscreen => {
                    self.config.cursor_bridge.pause_in_fullscreen =
                        !self.config.cursor_bridge.pause_in_fullscreen;
                    self.persist_bridge_config();
                }
                ConfiguratorEvent::ToggleBridgeWhileDragging => {
                    self.config.cursor_bridge.bridge_while_dragging =
                        !self.config.cursor_bridge.bridge_while_dragging;
                    self.persist_bridge_config();
                }
                ConfiguratorEvent::ToggleStartWithWindows => {
                    let next = !self.start_with_windows_cached;
                    let result = set_start_with_windows_elevated(next);
                    self.start_with_windows_cached = is_start_with_windows_enabled();
                    self.configurator_notice = match result {
                        StartupChangeResult::EnabledTask => {
                            Some("Elevated logon task enabled".to_string())
                        }
                        StartupChangeResult::Disabled => {
                            Some("Start with Windows disabled".to_string())
                        }
                        StartupChangeResult::Cancelled => {
                            Some("Administrator approval cancelled".to_string())
                        }
                        StartupChangeResult::Failed => {
                            Some("Failed to update startup task".to_string())
                        }
                    };
                    self.refresh_open_configurator();
                }
                ConfiguratorEvent::ToggleShowTrayIcon => {
                    self.config.show_tray_icon = !self.config.show_tray_icon;
                    if let Err(err) = self.config.save() {
                        log_runtime_msg("config", &format!("Failed to save config.json: {err}"));
                    }
                    self.sync_tray_visibility();
                    self.refresh_open_configurator();
                }
                ConfiguratorEvent::AddShortcuts => {
                    let report = add_start_menu_and_desktop_shortcuts();
                    self.configurator_notice = if report.all_ok() && report.already_existed {
                        Some("Start Menu & Desktop shortcuts verified".to_string())
                    } else if report.all_ok() {
                        Some("Start Menu & Desktop shortcuts added".to_string())
                    } else {
                        Some("Failed to add Start Menu or Desktop shortcut".to_string())
                    };
                    self.refresh_open_configurator();
                }
                ConfiguratorEvent::ReloadDeskProfile => {
                    self.configurator_notice = None;
                    self.on_reload_desk_profile();
                }
                ConfiguratorEvent::CalibrateInKerkenezDesk => {
                    self.try_launch_calibrate();
                }
                ConfiguratorEvent::OpenDeskFolder => {
                    if let Some(parent) = self.desk.desk_path().parent() {
                        let p = parent.to_path_buf();
                        let _ = open_folder_in_explorer(&p);
                    }
                }
                ConfiguratorEvent::ExitApp => unsafe {
                    let _ = PostMessageW(Some(self.ctrl_hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                },
            }
        }
    }

    fn on_reload_desk_profile(&mut self) {
        self.config = AppConfig::load();
        self.sync_tray_visibility();
        self.desk.update_override_path(
            self.config.cursor_bridge.desk_json_path_override.as_deref(),
            self.ctrl_hwnd,
        );
        self.cursor_bridge.update_config(&self.config.cursor_bridge);
        self.on_desk_updated();
    }

    fn handle_tray_action(&mut self, action: TrayAction) {
        match action {
            TrayAction::ToggleBridge => {
                self.config.cursor_bridge.enabled = !self.config.cursor_bridge.enabled;
                self.persist_bridge_config();
            }
            TrayAction::ToggleConfigurator => {
                self.toggle_configurator();
            }
            TrayAction::OpenConfigurator => {
                self.open_or_focus_configurator();
            }
            TrayAction::ReloadDeskProfile => {
                self.configurator_notice = None;
                self.on_reload_desk_profile();
            }
            TrayAction::CalibrateInKerkenezDesk => {
                self.try_launch_calibrate();
            }
            TrayAction::Exit => unsafe {
                let _ = PostMessageW(Some(self.ctrl_hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
        }
    }

    fn on_theme_changed(&mut self) {
        self.theme = read_system_theme();
        let theme = self.theme;
        if let Some(ref mut sb) = self.snap_bar {
            sb.set_theme(theme);
        }
        if let Some(ref mut cfg) = self.active_configurator {
            cfg.set_theme(theme);
        }
        for g in self.groups.values_mut() {
            g.frame.set_theme(theme);
            Self::refresh_group_icon_with_theme(theme, g);
            for slot in g.empty_slots.values_mut() {
                slot.set_theme(theme);
            }
        }
    }
}

unsafe extern "system" fn ctrl_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut GroupManager;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let mgr = &mut *ptr;

    match msg {
        WM_TIMER => {
            let tid = wparam.0;
            if tid == DRAG_POLL_TIMER_ID {
                match poll_active_drag() {
                    DragPoll::Active(drag) => {
                        if mgr.is_hwnd_fused(drag.hwnd) || mgr.is_own_ui_hwnd(drag.hwnd) {
                            cancel_active_drag();
                            if let Some(sb) = mgr.snap_bar.take() {
                                sb.kill_timers(hwnd);
                            }
                            if mgr.groups.is_empty() {
                                mgr.schedule_idle_cleanup();
                            }
                        } else {
                            let mut pt = POINT::default();
                            if GetCursorPos(&mut pt).is_ok() {
                                let edge_px = mgr.config.edge_trigger_px;
                                if let Some(sb) = mgr.ensure_snap_bar() {
                                    sb.on_drag_tick(pt, edge_px, drag.accessible, hwnd);
                                }
                            }
                        }
                    }
                    DragPoll::EndedPosted => {
                        // Keep mgr.snap_bar intact so WM_KERKENEZ_DRAG_END reads hovered selection.
                    }
                    DragPoll::Inactive => {
                        if let Some(sb) = mgr.snap_bar.take() {
                            sb.kill_timers(hwnd);
                        }
                        if mgr.groups.is_empty() {
                            mgr.schedule_idle_cleanup();
                        }
                    }
                }
            } else if tid == CLOSE_AUDIT_TIMER_ID {
                mgr.audit_closing_groups();
            } else if tid == IDLE_CLEANUP_TIMER_ID {
                mgr.run_idle_cleanup();
            } else if tid == WORKSPACE_LAUNCH_TIMER_ID {
                mgr.poll_pending_workspace_launches();
            } else if tid == DESK_RETRY_TIMER_ID {
                mgr.on_desk_retry_timer();
            } else if tid == BRIDGE_GUARD_TIMER_ID {
                mgr.on_bridge_foreground_check();
            } else if tid == LIMIT_BORDER_TIMER_ID {
                let done = mgr
                    .limit_border
                    .as_mut()
                    .map(|lb| lb.on_timer(hwnd))
                    .unwrap_or(false);
                if done {
                    mgr.limit_border = None;
                    if let Some(ref c) = mgr.ctx {
                        c.trim();
                    }
                }
            } else if let Some(ref mut sb) = mgr.snap_bar {
                sb.on_timer(tid, hwnd);
            } else if is_snap_bar_timer(tid) {
                let _ = KillTimer(Some(hwnd), tid);
            }
            LRESULT(0)
        }
        WM_KERKENEZ_DRAG_END => {
            let dropped_hwnd = HWND(wparam.0 as *mut _);
            let accessible = lparam.0 != 0;
            let sel = mgr
                .snap_bar
                .take()
                .and_then(|mut sb| sb.take_selection_and_cleanup(hwnd));
            if let Some(sel) = sel {
                if accessible && !dropped_hwnd.0.is_null() {
                    mgr.create_group_from_drop(dropped_hwnd, sel);
                }
            }
            if mgr.groups.is_empty() {
                mgr.schedule_idle_cleanup();
            } else if let Some(ref c) = mgr.ctx {
                c.trim();
            }
            LRESULT(0)
        }
        WM_KERKENEZ_PROCESS_EVENTS => {
            mgr.process_ui_events();
            LRESULT(0)
        }
        WM_KERKENEZ_FRAME_SYNC => {
            mgr.sync_group_bounds_fast(wparam.0 as u64, lparam.0 != 0);
            LRESULT(0)
        }
        WM_KERKENEZ_SPLITTER_DRAG => {
            mgr.handle_splitter_drag(wparam.0 as u64, lparam.0 as usize);
            LRESULT(0)
        }
        WM_KERKENEZ_RESTACK => {
            if !is_restacking() {
                if let Some(g) = mgr.groups.get(&(wparam.0 as u64)) {
                    let queued_followup = lparam.0 != 0;
                    if !g.frame.is_minimized()
                        && (!queued_followup || GroupManager::is_group_foreground(g))
                    {
                        restack_group_zorder(
                            g.frame.hwnd(),
                            &g.pane_and_slot_hwnds(),
                            g.active_top_hwnd(),
                            &g.overlay_hwnds(),
                            None,
                            g.always_on_top,
                            true,
                        );
                    }
                }
            }
            LRESULT(0)
        }
        WM_KERKENEZ_ASSIST_EVENT => {
            mgr.process_assist_events();
            LRESULT(0)
        }
        WM_KERKENEZ_CHILD_FOREGROUND => {
            let fg_hwnd = HWND(wparam.0 as *mut _);
            if !is_restacking() {
                let mut hit_group = None;
                for (&gid, g) in &mut mgr.groups {
                    if let Some(z) = g.find_zone_by_hwnd(fg_hwnd) {
                        g.active_zone = Some(z);
                        hit_group = Some(gid);
                        break;
                    }
                }
                if let Some(gid) = hit_group {
                    if let Some(g) = mgr.groups.get(&gid) {
                        if !g.frame.is_minimized() {
                            restack_group_zorder(
                                g.frame.hwnd(),
                                &g.pane_and_slot_hwnds(),
                                Some(fg_hwnd),
                                &g.overlay_hwnds(),
                                None,
                                g.always_on_top,
                                true,
                            );
                        }
                    }
                } else {
                    mgr.refresh_all_empty_slots();
                }
                mgr.on_bridge_foreground_check();
            }
            LRESULT(0)
        }
        WM_KERKENEZ_CHILD_MOVESIZE_END => {
            let child_hwnd = HWND(wparam.0 as *mut _);
            if !is_restacking() {
                let target_gid = mgr
                    .groups
                    .iter()
                    .find(|(_, g)| g.find_zone_by_hwnd(child_hwnd).is_some())
                    .map(|(&gid, _)| gid);
                if let Some(gid) = target_gid {
                    if let Some(mut group) = mgr.groups.remove(&gid) {
                        mgr.layout_and_stack_group(&mut group, false);
                        mgr.groups.insert(gid, group);
                    }
                }
            }
            LRESULT(0)
        }
        WM_KERKENEZ_CHILD_DESTROYED => {
            let dead_hwnd = HWND(wparam.0 as *mut _);
            let mut found = None;
            for (&gid, g) in &mgr.groups {
                if let Some(z) = g.find_zone_by_hwnd(dead_hwnd) {
                    found = Some((gid, z));
                    break;
                }
            }
            if let Some((gid, z)) = found {
                mgr.remove_dead_pane(gid, z);
            } else {
                mgr.refresh_all_empty_slots();
            }
            LRESULT(0)
        }
        WM_COPYDATA => {
            let cds = &*(lparam.0 as *const COPYDATASTRUCT);
            if cds.dwData == COPYDATA_OPEN_WORKSPACE && cds.cbData > 0 && !cds.lpData.is_null() {
                let slice =
                    std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
                let path_str = String::from_utf8_lossy(slice)
                    .trim_end_matches('\0')
                    .to_string();
                if !path_str.is_empty() {
                    mgr.open_workspace_file(Path::new(&path_str));
                }
                return LRESULT(1);
            }
            LRESULT(0)
        }
        WM_KERKENEZ_TRAY => {
            let action = mgr
                .tray
                .as_mut()
                .and_then(|t| t.handle_tray_message(wparam, lparam));
            if let Some(action) = action {
                mgr.handle_tray_action(action);
            }
            LRESULT(0)
        }
        WM_KERKENEZ_SHOW_CONFIGURATOR => {
            mgr.on_show_configurator();
            LRESULT(0)
        }
        WM_KERKENEZ_CONFIG_EVENT => {
            mgr.process_configurator_events();
            LRESULT(0)
        }
        WM_KERKENEZ_DESK_UPDATED => {
            mgr.on_desk_updated();
            LRESULT(0)
        }
        WM_KERKENEZ_BRIDGE_RESCUE => {
            mgr.on_bridge_rescue_hotkey();
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            mgr.on_display_topology_changed();
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            if matches!(wparam.0, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND) {
                mgr.on_display_topology_changed();
            }
            LRESULT(1)
        }
        WM_SETTINGCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED => {
            mgr.on_theme_changed();
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                mgr.shutdown();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            mgr.shutdown();
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => {
            if msg != 0
                && mgr
                    .tray
                    .as_ref()
                    .is_some_and(|t| t.taskbar_created_msg() == msg)
            {
                if let Some(ref mut t) = mgr.tray {
                    t.handle_taskbar_created();
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}
