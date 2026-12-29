#![allow(non_snake_case)]
#![windows_subsystem = "windows"]

mod core;
mod cursor;
mod desk;
mod group;
mod sys;
mod ui;

use crate::core::config::AppConfig;
use crate::core::geometry::RectI;
use crate::core::layout::{templates_for_aspect, AspectClass};
use crate::core::workspace::{SavedFramePlacement, WorkspaceConfig, WORKSPACE_SCHEMA_VERSION};
use crate::desk::math::{DisplayEdge, Vec2};
use crate::desk::transition::{self_test_transitions, TransitionParams};
use crate::desk::{enumerate_live_displays, DeskManager, DeskStatus};
use crate::group::manager::GroupManager;
use crate::sys::app_integration::{
    heal_all_install_locations_on_launch, parse_helper_cli_args, parse_uninstall_args,
    run_helper_cli_action, run_uninstall_command,
};
use crate::sys::elevation::enumerate_eligible_windows;
use crate::sys::recovery::{
    restore_journal_if_orphaned, restore_journal_unconditional, run_watchdog_mode, spawn_watchdog,
};
use crate::sys::theme::read_system_theme;
use crate::sys::workspace_os::{
    forward_open_workspace_to_running_instance, forward_show_configurator_to_running_instance,
    has_no_configurator_arg, parse_open_workspace_arg,
};
use crate::ui::configurator::ConfiguratorPopup;
use crate::ui::d2d::DCompContext;
use crate::ui::group_frame::GroupFrameWindow;
use crate::ui::limit_border::LimitBorderOverlay;
use crate::ui::snap_bar::SnapBarController;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HWND,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Console::{
    AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, TranslateMessage, MSG,
};

fn attach_console_if_needed() {
    unsafe {
        let h = GetStdHandle(STD_OUTPUT_HANDLE);
        if h.is_err() || h.unwrap().0.is_null() {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

fn run_self_test() -> i32 {
    attach_console_if_needed();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let exit_code = {
        let ctx = match DCompContext::new() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("FAIL: DCompContext::new failed: {e:?}");
                return 1;
            }
        };
        let theme = read_system_theme();
        println!(
            "Theme: dark_mode={}, accent=({:.2},{:.2},{:.2})",
            theme.dark_mode, theme.accent.r, theme.accent.g, theme.accent.b
        );

        let mut snap_bar = match SnapBarController::new(ctx.clone(), theme) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("FAIL: SnapBarController::new failed: {e:?}");
                return 1;
            }
        };
        println!("SnapBar (with PeekPill) + Ghost DComp surfaces initialized OK.");
        if let Err(e) = snap_bar.self_test_render() {
            eprintln!("FAIL: SnapBar self_test_render (DCompSurface::draw) failed: {e:?}");
            return 1;
        }
        println!("SnapBar DCompSurface::draw() verified OK.");

        let limit_border = match LimitBorderOverlay::new(ctx.clone()) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("FAIL: LimitBorderOverlay::new failed: {e:?}");
                return 1;
            }
        };
        println!("LimitBorderOverlay DComp surface initialized OK.");

        let frame = match GroupFrameWindow::new(
            ctx.clone(),
            999,
            RectI::new(-32000, -32000, -31400, -31600),
            96,
            theme,
            "SelfTest".into(),
        ) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("FAIL: GroupFrameWindow::new failed: {e:?}");
                return 1;
            }
        };
        println!("Host GroupFrame initialized OK.");
        if let Err(e) = ConfiguratorPopup::self_test_render(ctx.clone(), theme) {
            eprintln!("FAIL: ConfiguratorPopup::self_test_render failed: {e:?}");
            return 1;
        }
        println!("ConfiguratorPopup DComp surface initialized & rendered OK.");
        drop(frame);
        drop(limit_border);
        drop(snap_bar);

        let tmpl = &templates_for_aspect(AspectClass::Standard)[0];
        let sample_ws = WorkspaceConfig {
            version: WORKSPACE_SCHEMA_VERSION,
            name: "SelfTestWorkspace".into(),
            layout_template_id: tmpl.id.into(),
            layout: tmpl.root.clone(),
            frame: SavedFramePlacement::from_bounds(
                RectI::new(100, 80, 1500, 900),
                RectI::new(0, 0, 1920, 1032),
                false,
                false,
            ),
            panes: Vec::new(),
        };
        let test_path = std::env::temp_dir().join("kerkenez_selftest.kwindow");
        if let Err(e) = sample_ws.save_to_path(&test_path) {
            eprintln!("FAIL: WorkspaceConfig::save_to_path failed: {e:?}");
            return 1;
        }
        if let Err(e) = WorkspaceConfig::load_from_path(&test_path) {
            let _ = std::fs::remove_file(&test_path);
            eprintln!("FAIL: WorkspaceConfig::load_from_path failed: {e}");
            return 1;
        }
        let _ = std::fs::remove_file(&test_path);
        println!("WorkspaceConfig .kwindow round-trip verified OK.");

        let cfg_path = std::env::temp_dir().join("kerkenez_selftest_config.json");
        let cfg = AppConfig::default();
        if let Err(e) = cfg.save_to_path(&cfg_path) {
            eprintln!("FAIL: AppConfig::save_to_path failed: {e:?}");
            return 1;
        }
        let loaded_cfg = AppConfig::load_from_path(&cfg_path);
        let _ = std::fs::remove_file(&cfg_path);
        if loaded_cfg != cfg {
            eprintln!("FAIL: AppConfig + CursorBridgeConfig round-trip mismatch");
            return 1;
        }
        println!("AppConfig + CursorBridgeConfig atomic round-trip verified OK.");

        if let Err(e) = self_test_transitions() {
            eprintln!("FAIL: self_test_transitions failed: {e}");
            return 1;
        }
        println!("Synthetic 3-display DihedralEdge + ViewerRaycast transition round-trip OK.");

        let mut desk_mgr = DeskManager::new(AppConfig::load().cursor_bridge.desk_json_path_override.as_deref());
        let live = enumerate_live_displays();
        let _ = desk_mgr.reload_from_disk_with_live(&live, true);
        match desk_mgr.status() {
            DeskStatus::Ready(snap) => {
                println!(
                    "desk.v1.json: Ready — '{}' ({}/{} displays, exact={}, drifted={})",
                    snap.profile_name,
                    snap.matched_displays.len(),
                    snap.total_live_displays,
                    snap.exact_topology_match,
                    snap.arrangement_drifted
                );
            }
            DeskStatus::Missing(p) => {
                println!("desk.v1.json: missing at {} (OK for standalone/CI)", p.display());
            }
            DeskStatus::UnmatchedTopology {
                matched_count,
                total_live_count,
                total_profile_count,
                ..
            } => {
                println!(
                    "desk.v1.json: unmatched topology ({matched_count}/{total_profile_count} profile, {total_live_count} live)"
                );
            }
            DeskStatus::InvalidSchema(e) => {
                println!("desk.v1.json: invalid schema ({e})");
            }
            DeskStatus::ParseError(e) => {
                println!("desk.v1.json: parse error ({e})");
            }
        }

        let candidates = enumerate_eligible_windows(&[]);
        println!("Eligible top-level windows detected: {}", candidates.len());
        for c in candidates.iter().take(12) {
            println!(
                "  - [{}] {} ({}) accessible={}",
                c.exe_name, c.title, c.class_name, c.accessible
            );
        }
        0
    };

    unsafe {
        CoUninitialize();
    }
    if exit_code == 0 {
        println!("KerkenezWindow --self-test PASSED.");
    }
    exit_code
}

fn run_desk_status() -> i32 {
    attach_console_if_needed();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let cfg = AppConfig::load();
    let cb = &cfg.cursor_bridge;
    let mut desk_mgr = DeskManager::new(cb.desk_json_path_override.as_deref());
    let live = enumerate_live_displays();
    let retry_needed = desk_mgr.reload_from_disk_with_live(&live, true);

    println!("KerkenezWindow Desk Status");
    println!("  desk.v1.json : {}", desk_mgr.desk_path().display());
    println!(
        "  bridge cfg   : enabled={}, max_gap={:.0}mm, raycast={} ({:.0} deg), deadzone={}px, pause_fs={}, while_drag={}, speed_scaling={}",
        cb.enabled,
        cb.max_edge_gap_mm,
        cb.raycast_fallback,
        cb.raycast_max_angle_deg,
        cb.corner_deadzone_px,
        cb.pause_in_fullscreen,
        cb.bridge_while_dragging,
        cb.speed_scaling
    );
    println!(
        "  live displays: {} (gdi_count={}, incomplete={}, retry_needed={})",
        live.displays.len(),
        live.gdi_monitor_count,
        live.enumeration_incomplete,
        retry_needed
    );
    for d in &live.displays {
        println!(
            "    - {} ({}) fp={} rect=({},{},{}x{}) virt={} prim={}",
            d.gdi_device_name,
            d.friendly_name,
            d.edid_fingerprint,
            d.pixel_rect.x,
            d.pixel_rect.y,
            d.pixel_rect.width,
            d.pixel_rect.height,
            d.is_virtual,
            d.is_primary
        );
    }

    match desk_mgr.status() {
        DeskStatus::Ready(snap) => {
            println!(
                "  match status : Ready — '{}' ({}/{} displays, exact={}, drifted={})",
                snap.profile_name,
                snap.matched_displays.len(),
                snap.total_live_displays,
                snap.exact_topology_match,
                snap.arrangement_drifted
            );
            let params = TransitionParams {
                max_edge_gap_mm: cb.max_edge_gap_mm,
                raycast_fallback: cb.raycast_fallback,
                raycast_max_angle_deg: cb.raycast_max_angle_deg,
                corner_deadzone_px: cb.corner_deadzone_px,
                entry_margin_px: 2,
            };
            for (idx, m) in snap.matched_displays.iter().enumerate() {
                let pd = &snap.topology.displays[idx];
                println!(
                    "    * [{}] '{}' tier={:?} drifted={} rect=({},{},{}x{}) {:.2}x{:.2} px/mm",
                    idx,
                    m.node.display_name,
                    m.match_tier,
                    m.arrangement_drifted,
                    m.live_pixel_rect.x,
                    m.live_pixel_rect.y,
                    m.live_pixel_rect.width,
                    m.live_pixel_rect.height,
                    pd.px_per_mm_x,
                    pd.px_per_mm_y
                );
                for edge in DisplayEdge::ALL {
                    let (u, v, dir) = match edge {
                        DisplayEdge::Left => (0.0, 0.5, Vec2::new(-1.0, 0.0)),
                        DisplayEdge::Right => (1.0, 0.5, Vec2::new(1.0, 0.0)),
                        DisplayEdge::Top => (0.5, 0.0, Vec2::new(0.0, -1.0)),
                        DisplayEdge::Bottom => (0.5, 1.0, Vec2::new(0.0, 1.0)),
                    };
                    match snap.topology.resolve_transition(idx, u, v, dir, &params) {
                        Some(hit) => {
                            let target_name = &snap.topology.displays[hit.target_display_idx].display_name;
                            println!(
                                "        {edge:?} -> '{target_name}' ({:?}, gap={:.1}mm, px=({},{}))",
                                hit.method, hit.gap_mm, hit.target_px_x, hit.target_px_y
                            );
                        }
                        None => println!("        {edge:?} -> none"),
                    }
                }
            }
        }
        DeskStatus::Missing(p) => {
            println!("  match status : Missing ({})", p.display());
        }
        DeskStatus::InvalidSchema(e) => {
            println!("  match status : InvalidSchema ({e})");
        }
        DeskStatus::ParseError(e) => {
            println!("  match status : ParseError ({e})");
        }
        DeskStatus::UnmatchedTopology {
            active_profile_name,
            matched_count,
            total_live_count,
            total_profile_count,
        } => {
            println!(
                "  match status : UnmatchedTopology (profile={active_profile_name:?}, {matched_count}/{total_profile_count} profile, {total_live_count} live)"
            );
        }
    }
    0
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && args[1] == "--watchdog" {
        if let Ok(pid) = args[2].parse::<u32>() {
            run_watchdog_mode(pid);
        }
        return;
    }
    if args.len() >= 2 && args[1] == "--self-test" {
        let code = run_self_test();
        std::process::exit(code);
    }
    if args.len() >= 2 && args[1] == "--desk-status" {
        let code = run_desk_status();
        std::process::exit(code);
    }

    let args_os: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if let Some(action) = parse_helper_cli_args(&args_os) {
        let code = run_helper_cli_action(action);
        std::process::exit(code);
    }
    if let Some(quiet) = parse_uninstall_args(&args_os) {
        let code = run_uninstall_command(quiet);
        std::process::exit(code);
    }
    let open_path = parse_open_workspace_arg(&args_os);
    let no_configurator = has_no_configurator_arg(&args_os);

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // Single-instance check (also handles ERROR_ACCESS_DENIED when an elevated instance owns the mutex)
    let mutex_handle = unsafe {
        let name: Vec<u16> = "Local\\KerkenezWindow_SingleInstance_v1"
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let create_res = CreateMutexW(None, true, PCWSTR(name.as_ptr()));
        let last_err = GetLastError();
        let already_running = match &create_res {
            Ok(_) => last_err == ERROR_ALREADY_EXISTS,
            Err(e) => e.code() == ERROR_ACCESS_DENIED.to_hresult(),
        };
        let h = create_res.ok();
        if already_running {
            if let Some(ref p) = open_path {
                let _ = forward_open_workspace_to_running_instance(p);
            } else if !no_configurator {
                let _ = forward_show_configurator_to_running_instance();
            }
            if let Some(mh) = h {
                let _ = CloseHandle(mh);
            }
            return;
        }
        h
    };

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    heal_all_install_locations_on_launch();

    // Restore any windows left behind by an unclean crash of a previous instance
    restore_journal_if_orphaned();

    // Panic hook ensures any fused windows are restored cleanly even on panic
    std::panic::set_hook(Box::new(|info| {
        let _ = info;
        restore_journal_unconditional();
    }));

    // Spawn 0%-CPU out-of-process watchdog that cleans up if this process is terminated
    let mut watchdog_child = spawn_watchdog();

    {
        let mut mgr = match GroupManager::create() {
            Ok(m) => m,
            Err(_) => {
                restore_journal_unconditional();
                if let Some(ref mut c) = watchdog_child {
                    let _ = c.kill();
                }
                unsafe {
                    CoUninitialize();
                }
                if let Some(mh) = mutex_handle {
                    unsafe {
                        let _ = CloseHandle(mh);
                    }
                }
                return;
            }
        };

        if let Some(ref p) = open_path {
            mgr.open_workspace_file(p);
        } else if !no_configurator {
            mgr.show_configurator_on_startup();
        }

        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, Some(HWND::default()), 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        mgr.shutdown();
    }

    if let Some(ref mut c) = watchdog_child {
        let _ = c.kill();
        let _ = c.wait();
    }

    unsafe {
        CoUninitialize();
        if let Some(mh) = mutex_handle {
            let _ = CloseHandle(mh);
        }
    }
}
