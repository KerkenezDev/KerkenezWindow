#![allow(non_snake_case)]
#![windows_subsystem = "windows"]

mod core;
mod group;
mod sys;
mod ui;

use crate::core::geometry::RectI;
use crate::core::layout::{templates_for_aspect, AspectClass};
use crate::core::workspace::{SavedFramePlacement, WorkspaceConfig, WORKSPACE_SCHEMA_VERSION};
use crate::group::manager::GroupManager;
use crate::sys::elevation::enumerate_eligible_windows;
use crate::sys::recovery::{
    restore_journal_if_orphaned, restore_journal_unconditional, run_watchdog_mode, spawn_watchdog,
};
use crate::sys::theme::read_system_theme;
use crate::sys::workspace_os::{
    ensure_kwindow_file_association, forward_open_workspace_to_running_instance,
    parse_open_workspace_arg,
};
use crate::ui::d2d::DCompContext;
use crate::ui::group_frame::GroupFrameWindow;
use crate::ui::limit_border::LimitBorderOverlay;
use crate::ui::snap_bar::SnapBarController;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND};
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

    let args_os: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let open_path = parse_open_workspace_arg(&args_os);

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // Single-instance check
    let mutex_handle = unsafe {
        let name: Vec<u16> = "Local\\KerkenezWindow_SingleInstance_v1"
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let h = CreateMutexW(None, true, PCWSTR(name.as_ptr())).ok();
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Some(ref p) = open_path {
                let _ = forward_open_workspace_to_running_instance(p);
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

    ensure_kwindow_file_association();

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
