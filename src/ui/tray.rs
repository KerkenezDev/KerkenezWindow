use std::path::PathBuf;
use std::process::Command;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, GetSystemMetrics, LoadIconW,
    LoadImageW, PostMessageW, RegisterWindowMessageW, SetForegroundWindow, TrackPopupMenuEx,
    HICON, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED, MF_CHECKED, MF_SEPARATOR, MF_STRING,
    MF_UNCHECKED, SM_CXSMICON, SM_CYSMICON, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP,
    WM_CONTEXTMENU, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
};

pub const WM_KERKENEZ_TRAY: u32 = WM_APP + 60;
const TRAY_ICON_ID: u32 = 1;

const MENU_ID_TOGGLE_BRIDGE: u32 = 1001;
const MENU_ID_CONFIGURE: u32 = 1002;
const MENU_ID_RELOAD_DESK: u32 = 1003;
const MENU_ID_CALIBRATE_DESK: u32 = 1004;
const MENU_ID_EXIT: u32 = 1005;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayStatus {
    pub bridge_enabled: bool,
    pub paused_fullscreen: bool,
    pub profile_label: Option<String>,
}

impl TrayStatus {
    pub fn tooltip_text(&self) -> String {
        if !self.bridge_enabled {
            return "KerkenezWindow — 3D Bridge Off".to_string();
        }
        if self.paused_fullscreen {
            return "KerkenezWindow — 3D Bridge Paused (Fullscreen)".to_string();
        }
        match self.profile_label.as_deref() {
            Some(name) if !name.trim().is_empty() => {
                format!("KerkenezWindow — 3D Bridge On ({})", name.trim())
            }
            _ => "KerkenezWindow — No desk profile".to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ToggleConfigurator,
    OpenConfigurator,
    ToggleBridge,
    ReloadDeskProfile,
    CalibrateInKerkenezDesk,
    Exit,
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub fn copy_utf16_truncated(dst: &mut [u16], text: &str) {
    dst.fill(0);
    if dst.is_empty() {
        return;
    }
    let max_units = dst.len() - 1;
    let mut written = 0usize;
    let mut buf = [0u16; 2];
    for ch in text.chars() {
        let encoded = ch.encode_utf16(&mut buf);
        if written + encoded.len() > max_units {
            break;
        }
        dst[written..written + encoded.len()].copy_from_slice(encoded);
        written += encoded.len();
    }
}

fn load_app_small_icon() -> HICON {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let cx = GetSystemMetrics(SM_CXSMICON).max(16);
        let cy = GetSystemMetrics(SM_CYSMICON).max(16);
        if let Ok(handle) = LoadImageW(
            Some(hinst),
            PCWSTR(1 as *const u16),
            IMAGE_ICON,
            cx,
            cy,
            LR_DEFAULTCOLOR | LR_SHARED,
        ) {
            if !handle.0.is_null() {
                return HICON(handle.0);
            }
        }
        LoadIconW(Some(hinst), PCWSTR(1 as *const u16)).unwrap_or_default()
    }
}

pub struct TrayIcon {
    owner_hwnd: HWND,
    icon: HICON,
    taskbar_created_msg: u32,
    status: TrayStatus,
    added: bool,
}

impl TrayIcon {
    pub fn new(owner_hwnd: HWND, status: TrayStatus) -> Self {
        let taskbar_created_msg = unsafe {
            let name_w = to_wide_null("TaskbarCreated");
            RegisterWindowMessageW(PCWSTR(name_w.as_ptr()))
        };
        let icon = load_app_small_icon();
        let mut tray = Self {
            owner_hwnd,
            icon,
            taskbar_created_msg,
            status,
            added: false,
        };
        tray.add();
        tray
    }

    pub fn taskbar_created_msg(&self) -> u32 {
        self.taskbar_created_msg
    }

    pub fn handle_taskbar_created(&mut self) {
        self.added = false;
        self.add();
    }

    pub fn update_status(&mut self, status: TrayStatus) {
        self.status = status;
        if self.added {
            let nid = self.build_nid(NIF_MESSAGE | NIF_ICON | NIF_TIP);
            unsafe {
                if !Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() {
                    self.added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
                }
            }
        } else {
            self.add();
        }
    }

    pub fn handle_tray_message(&mut self, _wparam: WPARAM, lparam: LPARAM) -> Option<TrayAction> {
        let event = (lparam.0 & 0xFFFF) as u32;
        match event {
            WM_LBUTTONUP => Some(TrayAction::ToggleConfigurator),
            WM_RBUTTONUP | WM_CONTEXTMENU => self.show_context_menu(),
            _ => None,
        }
    }

    pub fn remove(&mut self) {
        if !self.added {
            return;
        }
        let nid = self.build_nid(Default::default());
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
        self.added = false;
    }

    fn add(&mut self) {
        let nid = self.build_nid(NIF_MESSAGE | NIF_ICON | NIF_TIP);
        unsafe {
            self.added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
        }
    }

    fn build_nid(&self, flags: windows::Win32::UI::Shell::NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.owner_hwnd,
            uID: TRAY_ICON_ID,
            uFlags: flags,
            uCallbackMessage: WM_KERKENEZ_TRAY,
            hIcon: self.icon,
            ..Default::default()
        };
        let tip = self.status.tooltip_text();
        copy_utf16_truncated(&mut nid.szTip, &tip);
        nid
    }

    fn show_context_menu(&self) -> Option<TrayAction> {
        unsafe {
            let hmenu = CreatePopupMenu().ok()?;
            let bridge_flags = if self.status.bridge_enabled {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING | MF_UNCHECKED
            };

            let s_bridge = to_wide_null("3D Cursor Bridge");
            let s_configure = to_wide_null("Configure...");
            let s_reload = to_wide_null("Reload Desk Profile");
            let s_calibrate = to_wide_null("Calibrate in KerkenezDesk");
            let s_exit = to_wide_null("Exit KerkenezWindow");

            let _ = AppendMenuW(
                hmenu,
                bridge_flags,
                MENU_ID_TOGGLE_BRIDGE as usize,
                PCWSTR(s_bridge.as_ptr()),
            );
            let _ = AppendMenuW(
                hmenu,
                MF_STRING,
                MENU_ID_CONFIGURE as usize,
                PCWSTR(s_configure.as_ptr()),
            );
            let _ = AppendMenuW(
                hmenu,
                MF_STRING,
                MENU_ID_RELOAD_DESK as usize,
                PCWSTR(s_reload.as_ptr()),
            );
            let _ = AppendMenuW(
                hmenu,
                MF_STRING,
                MENU_ID_CALIBRATE_DESK as usize,
                PCWSTR(s_calibrate.as_ptr()),
            );
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(
                hmenu,
                MF_STRING,
                MENU_ID_EXIT as usize,
                PCWSTR(s_exit.as_ptr()),
            );

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);

            // Required per Win32 docs so outside clicks dismiss tray popup menus reliably.
            let _ = SetForegroundWindow(self.owner_hwnd);
            let cmd = TrackPopupMenuEx(
                hmenu,
                (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY).0,
                pt.x,
                pt.y,
                self.owner_hwnd,
                None,
            );
            let _ = PostMessageW(Some(self.owner_hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(hmenu);

            match cmd.0 as u32 {
                MENU_ID_TOGGLE_BRIDGE => Some(TrayAction::ToggleBridge),
                MENU_ID_CONFIGURE => Some(TrayAction::OpenConfigurator),
                MENU_ID_RELOAD_DESK => Some(TrayAction::ReloadDeskProfile),
                MENU_ID_CALIBRATE_DESK => Some(TrayAction::CalibrateInKerkenezDesk),
                MENU_ID_EXIT => Some(TrayAction::Exit),
                _ => None,
            }
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.remove();
    }
}

pub fn locate_kerkenez_desk_exe(override_path: Option<&str>) -> Option<PathBuf> {
    if let Some(raw) = override_path {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("KerkenezDesk.exe"));
            if let Some(parent) = dir.parent() {
                candidates.push(parent.join("KerkenezDesk").join("KerkenezDesk.exe"));
            }
        }
    }
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local_app_data);
        candidates.push(base.join("Kerkenez").join("bin").join("KerkenezDesk.exe"));
        candidates.push(
            base.join("Kerkenez")
                .join("KerkenezDesk")
                .join("KerkenezDesk.exe"),
        );
        candidates.push(base.join("KerkenezDesk").join("KerkenezDesk.exe"));
        candidates.push(
            base.join("Programs")
                .join("KerkenezDesk")
                .join("KerkenezDesk.exe"),
        );
    }
    if let Ok(program_files) = std::env::var("ProgramFiles") {
        candidates.push(
            PathBuf::from(program_files)
                .join("KerkenezDesk")
                .join("KerkenezDesk.exe"),
        );
    }

    for candidate in candidates {
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("KerkenezDesk.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

pub fn launch_kerkenez_desk_calibrate(override_path: Option<&str>) -> bool {
    let Some(exe) = locate_kerkenez_desk_exe(override_path) else {
        return false;
    };
    Command::new(exe).args(["--mode", "photo"]).spawn().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_reflects_bridge_and_profile_states() {
        let off = TrayStatus {
            bridge_enabled: false,
            paused_fullscreen: false,
            profile_label: Some("Desk Setup".into()),
        };
        assert_eq!(off.tooltip_text(), "KerkenezWindow — 3D Bridge Off");

        let paused = TrayStatus {
            bridge_enabled: true,
            paused_fullscreen: true,
            profile_label: Some("Desk Setup (3/3 displays)".into()),
        };
        assert_eq!(
            paused.tooltip_text(),
            "KerkenezWindow — 3D Bridge Paused (Fullscreen)"
        );

        let on_with_profile = TrayStatus {
            bridge_enabled: true,
            paused_fullscreen: false,
            profile_label: Some("Desk Setup".into()),
        };
        assert_eq!(
            on_with_profile.tooltip_text(),
            "KerkenezWindow — 3D Bridge On (Desk Setup)"
        );

        let on_no_profile = TrayStatus {
            bridge_enabled: true,
            paused_fullscreen: false,
            profile_label: None,
        };
        assert_eq!(
            on_no_profile.tooltip_text(),
            "KerkenezWindow — No desk profile"
        );

        let on_blank_profile = TrayStatus {
            bridge_enabled: true,
            paused_fullscreen: false,
            profile_label: Some("   ".into()),
        };
        assert_eq!(
            on_blank_profile.tooltip_text(),
            "KerkenezWindow — No desk profile"
        );
    }

    #[test]
    fn copy_utf16_truncated_handles_non_ascii_and_bounds() {
        let mut buf = [0xFFFFu16; 128];
        let text = "KerkenezWindow — 3D Bridge On (Desk Setup)";
        copy_utf16_truncated(&mut buf, text);
        let nul_pos = buf.iter().position(|&u| u == 0).expect("null terminator");
        let decoded = String::from_utf16_lossy(&buf[..nul_pos]);
        assert_eq!(decoded, text);

        // Long string exceeding buffer length must truncate cleanly and stay null-terminated.
        let mut small = [0xFFFFu16; 16];
        let long_text = format!("A—{}", "x".repeat(40));
        copy_utf16_truncated(&mut small, &long_text);
        assert_eq!(small[15], 0);
        let end = small.iter().position(|&u| u == 0).unwrap();
        assert_eq!(end, 15);
        assert_eq!(String::from_utf16_lossy(&small[..end]), "A—xxxxxxxxxxxxx");

        // Surrogate pair boundary: 4-byte emoji takes 2 UTF-16 code units and must not split.
        let mut pair_buf = [0xFFFFu16; 4]; // room for 3 units + NUL
        copy_utf16_truncated(&mut pair_buf, "AB😀C");
        let end = pair_buf.iter().position(|&u| u == 0).unwrap();
        assert_eq!(String::from_utf16_lossy(&pair_buf[..end]), "AB");
    }
}
