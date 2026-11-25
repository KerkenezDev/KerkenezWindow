use crate::core::config::AppConfig;
use crate::core::geometry::RectI;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command};
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWM_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT,
};
use windows::Win32::Graphics::Gdi::SetWindowRgn;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Memory::SetProcessWorkingSetSizeEx;
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::Shell::{ITaskbarList, TaskbarList};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowThreadProcessId, IsWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    GWL_EXSTYLE, GWL_STYLE, HWND_TOP, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOZORDER, SW_SHOWNOACTIVATE,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowSnapshot {
    pub hwnd: isize,
    pub pid: u32,
    pub orig_style: isize,
    pub orig_ex_style: isize,
    pub orig_rect: [i32; 4], // [left, top, right, bottom]
    pub hidden_from_taskbar: bool,
    pub hidden_via_sw_hide: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ActiveJournal {
    pub owner_pid: u32,
    pub snapshots: Vec<WindowSnapshot>,
}

pub fn journal_path() -> PathBuf {
    AppConfig::data_dir().join("active_state.json")
}

pub fn save_journal(snapshots: &[WindowSnapshot]) {
    let path = journal_path();
    if snapshots.is_empty() {
        let _ = fs::remove_file(&path);
        return;
    }
    let dir = AppConfig::data_dir();
    let _ = fs::create_dir_all(&dir);
    let journal = ActiveJournal {
        owner_pid: std::process::id(),
        snapshots: snapshots.to_vec(),
    };
    let tmp = dir.join("active_state.json.tmp");
    if let Ok(json) = serde_json::to_string_pretty(&journal) {
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

pub fn clear_journal() {
    let _ = fs::remove_file(journal_path());
}

pub fn load_journal() -> Option<ActiveJournal> {
    let text = fs::read_to_string(journal_path()).ok()?;
    serde_json::from_str::<ActiveJournal>(&text).ok()
}

pub fn restore_window_snapshot(snap: &WindowSnapshot, taskbar: Option<&ITaskbarList>, target_rect: Option<RectI>) {
    unsafe {
        let hwnd = HWND(snap.hwnd as *mut _);
        if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() {
            return;
        }
        // Guard against HWND recycling after process exit.
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != snap.pid || pid == 0 {
            return;
        }

        // Remove any region clip first.
        let _ = SetWindowRgn(hwnd, None, true);

        // Restore DWM corner preference and default border color (0xFFFFFFFF = DWMWA_COLOR_DEFAULT).
        let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_DEFAULT;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        let default_border: u32 = 0xFFFF_FFFF;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&default_border as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );

        // Restore original Win32 styles.
        SetWindowLongPtrW(hwnd, GWL_STYLE, snap.orig_style);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, snap.orig_ex_style);

        if snap.hidden_via_sw_hide {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }

        if let Some(tb) = taskbar {
            if snap.hidden_from_taskbar {
                let _ = tb.AddTab(hwnd);
            }
        }

        if let Some(r) = target_rect {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOP),
                r.left,
                r.top,
                r.width(),
                r.height(),
                SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOZORDER,
            );
        } else {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOP),
                snap.orig_rect[0],
                snap.orig_rect[1],
                snap.orig_rect[2] - snap.orig_rect[0],
                snap.orig_rect[3] - snap.orig_rect[1],
                SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
    }
}

pub fn restore_journal_unconditional() {
    if let Some(journal) = load_journal() {
        if !journal.snapshots.is_empty() {
            restore_all_from_journal(&journal);
        } else {
            clear_journal();
        }
    }
}

pub fn restore_journal_if_orphaned() {
    let Some(journal) = load_journal() else {
        return;
    };
    if journal.snapshots.is_empty() {
        clear_journal();
        return;
    }

    // Check if owner_pid is still alive (only restore if dead or different from current).
    if journal.owner_pid != 0 && journal.owner_pid != std::process::id() {
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, journal.owner_pid) {
                let wait = WaitForSingleObject(h, 0);
                let _ = CloseHandle(h);
                if wait.0 == 0x0000_0102 {
                    // WAIT_TIMEOUT: previous instance is still alive.
                    return;
                }
            }
        }
    }

    restore_all_from_journal(&journal);
}

fn restore_all_from_journal(journal: &ActiveJournal) {
    unsafe {
        let tb: Option<ITaskbarList> = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok();
        if let Some(ref list) = tb {
            let _ = list.HrInit();
        }
        for snap in &journal.snapshots {
            // Keep current visible geometry if valid, otherwise orig_rect.
            restore_window_snapshot(snap, tb.as_ref(), None);
        }
    }
    clear_journal();
}

pub fn spawn_watchdog() -> Option<Child> {
    let exe = std::env::current_exe().ok()?;
    let pid = std::process::id();
    Command::new(exe)
        .arg("--watchdog")
        .arg(pid.to_string())
        .spawn()
        .ok()
}

pub fn trim_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSizeEx(
            GetCurrentProcess(),
            usize::MAX,
            usize::MAX,
            Default::default(),
        );
    }
}

/// Runs in the background `--watchdog <parent_pid>` process at 0.00% CPU.
pub fn run_watchdog_mode(parent_pid: u32) {
    unsafe {
        trim_working_set();
        if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, parent_pid) {
            let _ = WaitForSingleObject(handle, INFINITE);
            let _ = CloseHandle(handle);
        }

        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if let Some(journal) = load_journal() {
            if !journal.snapshots.is_empty() {
                restore_all_from_journal(&journal);
            } else {
                clear_journal();
            }
        }
        CoUninitialize();
    }
}

pub fn snapshot_from_rect(
    hwnd: HWND,
    pid: u32,
    orig_style: isize,
    orig_ex_style: isize,
    orig_rect: RECT,
) -> WindowSnapshot {
    WindowSnapshot {
        hwnd: hwnd.0 as isize,
        pid,
        orig_style,
        orig_ex_style,
        orig_rect: [orig_rect.left, orig_rect.top, orig_rect.right, orig_rect.bottom],
        hidden_from_taskbar: false,
        hidden_via_sw_hide: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_serialization_roundtrip_preserves_snapshots() {
        let snap = snapshot_from_rect(
            HWND(0x1234isize as *mut _),
            4242,
            0x14CF_0000,
            0x0004_0100,
            RECT {
                left: 100,
                top: 120,
                right: 900,
                bottom: 720,
            },
        );
        let journal = ActiveJournal {
            owner_pid: 9999,
            snapshots: vec![snap],
        };
        let json = serde_json::to_string_pretty(&journal).unwrap();
        let parsed: ActiveJournal = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.owner_pid, 9999);
        assert_eq!(parsed.snapshots.len(), 1);
        assert_eq!(parsed.snapshots[0].hwnd, 0x1234);
        assert_eq!(parsed.snapshots[0].pid, 4242);
        assert_eq!(parsed.snapshots[0].orig_rect, [100, 120, 900, 720]);
    }
}
