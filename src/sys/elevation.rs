use std::cell::OnceCell;
use std::ffi::c_void;
use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Security::{
    GetSidIdentifierAuthority, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation,
    TokenElevation, TokenIntegrityLevel, TokenUser, TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetClassNameW, GetWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, GA_ROOT, GWL_EXSTYLE, GWL_STYLE, GW_OWNER, WS_CHILD, WS_EX_APPWINDOW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

#[derive(Debug, Clone)]
pub struct WindowCandidate {
    pub hwnd: HWND,
    pub title: String,
    pub class_name: String,
    pub exe_name: String,
    pub accessible: bool,
}

pub fn own_integrity_rid() -> u32 {
    thread_local! {
        static OWN_RID: OnceCell<u32> = const { OnceCell::new() };
    }
    OWN_RID.with(|cell| {
        *cell.get_or_init(|| unsafe {
            let mut token = HANDLE::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return 0x2000; // Medium IL fallback
            }
            let rid = read_token_integrity_rid(token).unwrap_or(0x2000);
            let _ = CloseHandle(token);
            rid
        })
    })
}

unsafe fn read_token_integrity_rid(token: HANDLE) -> Option<u32> {
    let mut len = 0u32;
    let _ = GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut len);
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    if GetTokenInformation(
        token,
        TokenIntegrityLevel,
        Some(buf.as_mut_ptr() as *mut c_void),
        len,
        &mut len,
    )
    .is_err()
    {
        return None;
    }
    let tml = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
    let sid = tml.Label.Sid;
    let count_ptr = GetSidSubAuthorityCount(sid);
    if count_ptr.is_null() {
        return None;
    }
    let count = *count_ptr as u32;
    if count == 0 {
        return None;
    }
    let sub_auth = GetSidSubAuthority(sid, count - 1);
    if sub_auth.is_null() {
        return None;
    }
    Some(*sub_auth)
}

/// Returns `true` if the current process token is elevated (Administrator).
pub fn is_process_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return own_integrity_rid() >= 0x3000;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        if ok {
            elev.TokenIsElevated != 0
        } else {
            own_integrity_rid() >= 0x3000
        }
    }
}

/// Returns the current process token's user SID formatted as `S-1-...`.
pub fn current_user_sid_string() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return None;
        }
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        if len == 0 {
            let _ = CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut c_void),
            len,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        if !ok {
            return None;
        }
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let sid = tu.User.Sid;
        if sid.0.is_null() {
            return None;
        }
        let auth_ptr = GetSidIdentifierAuthority(sid);
        let count_ptr = GetSidSubAuthorityCount(sid);
        if auth_ptr.is_null() || count_ptr.is_null() {
            return None;
        }
        let val = (*auth_ptr).Value;
        let auth: u64 = ((val[0] as u64) << 40)
            | ((val[1] as u64) << 32)
            | ((val[2] as u64) << 24)
            | ((val[3] as u64) << 16)
            | ((val[4] as u64) << 8)
            | (val[5] as u64);
        let count = *count_ptr as u32;
        let mut s = format!("S-1-{auth}");
        for i in 0..count {
            let sub = GetSidSubAuthority(sid, i);
            if sub.is_null() {
                return None;
            }
            s.push('-');
            s.push_str(&(*sub).to_string());
        }
        Some(s)
    }
}

/// Returns `true` if `KerkenezWindow` has sufficient UIPI integrity level to control `hwnd`.
pub fn is_window_accessible(hwnd: HWND) -> bool {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return false;
        }
        if pid == std::process::id() {
            return true;
        }
        let Ok(proc_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut token = HANDLE::default();
        let ok = if OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token).is_ok() {
            let target_rid = read_token_integrity_rid(token).unwrap_or(u32::MAX);
            let _ = CloseHandle(token);
            target_rid <= own_integrity_rid()
        } else {
            false
        };
        let _ = CloseHandle(proc_handle);
        ok
    }
}

pub fn get_window_class(hwnd: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 256];
        let len = GetClassNameW(hwnd, &mut buf);
        if len <= 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buf[..len as usize])
        }
    }
}

pub fn get_window_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let actual = GetWindowTextW(hwnd, &mut buf);
        if actual <= 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buf[..actual as usize])
        }
    }
}

pub fn get_process_exe_name(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let Ok(proc_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 512];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(proc_handle);
        if !ok || size == 0 {
            return String::new();
        }
        let full = String::from_utf16_lossy(&buf[..size as usize]);
        full.rsplit('\\').next().unwrap_or(&full).to_string()
    }
}

pub fn is_window_cloaked(hwnd: HWND) -> bool {
    unsafe {
        let mut cloaked: u32 = 0;
        let hr = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        hr.is_ok() && cloaked != 0
    }
}

pub fn is_shell_or_own_class(class_name: &str) -> bool {
    matches!(
        class_name,
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Progman"
            | "WorkerW"
            | "Windows.UI.Core.CoreWindow"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "MultitaskingViewFrame"
            | "TaskListThumbnailWnd"
            | "Xaml_WindowedPopupClass"
    ) || class_name.starts_with("Kerkenez_")
}

pub fn is_eligible_top_level_window(hwnd: HWND) -> bool {
    unsafe {
        if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        if GetAncestor(hwnd, GA_ROOT) != hwnd {
            return false;
        }
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return false;
        }
        if is_window_cloaked(hwnd) {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return false;
        }

        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if (style & WS_CHILD.0) != 0 {
            return false;
        }
        if (ex_style & WS_EX_NOACTIVATE.0) != 0 {
            return false;
        }
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 && (ex_style & WS_EX_APPWINDOW.0) == 0 {
            return false;
        }
        if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
            if !owner.0.is_null() && (ex_style & WS_EX_APPWINDOW.0) == 0 {
                return false;
            }
        }

        let class_name = get_window_class(hwnd);
        if is_shell_or_own_class(&class_name) {
            return false;
        }

        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return false;
        }
        if (rect.right - rect.left) < 120 || (rect.bottom - rect.top) < 80 {
            return false;
        }

        let title = get_window_title(hwnd);
        if title.is_empty() {
            return false;
        }

        true
    }
}

pub fn enumerate_eligible_windows(exclude: &[HWND]) -> Vec<WindowCandidate> {
    struct EnumCtx<'a> {
        exclude: &'a [HWND],
        out: Vec<WindowCandidate>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut EnumCtx<'_>);
        if ctx.exclude.iter().any(|&h| h == hwnd) {
            return BOOL(1);
        }
        if !is_eligible_top_level_window(hwnd) {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        ctx.out.push(WindowCandidate {
            hwnd,
            title: get_window_title(hwnd),
            class_name: get_window_class(hwnd),
            exe_name: get_process_exe_name(pid),
            accessible: is_window_accessible(hwnd),
        });
        BOOL(1)
    }

    let mut ctx = EnumCtx {
        exclude,
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM((&mut ctx as *mut EnumCtx<'_>) as isize));
    }
    ctx.out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_user_sid_string_formats_valid_windows_sid() {
        let sid = current_user_sid_string().expect("current user SID should resolve");
        assert!(
            sid.starts_with("S-1-"),
            "unexpected SID prefix: {sid}"
        );
        let parts: Vec<&str> = sid.split('-').collect();
        assert!(
            parts.len() >= 4,
            "SID should have authority and sub-authorities: {sid}"
        );
        for p in &parts[1..] {
            assert!(p.parse::<u64>().is_ok(), "non-numeric SID segment: {p} in {sid}");
        }
    }

    #[test]
    fn is_process_elevated_matches_integrity_level() {
        let elevated = is_process_elevated();
        let high_il = own_integrity_rid() >= 0x3000;
        assert_eq!(elevated, high_il);
    }
}
