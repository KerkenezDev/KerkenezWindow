use crate::core::workspace::{sanitize_filename, PaneLaunchKind, SavedPane};
use crate::sys::elevation::{get_process_exe_name, get_window_class};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HWND, LPARAM,
    SHANDLE_PTR, WPARAM,
};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemFree, IBindCtx, IServiceProvider, CLSCTX_ALL,
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WOW64_64KEY, KEY_WRITE,
    REG_OPEN_CREATE_OPTIONS, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    ApplicationActivationManager, FOLDERID_Desktop, FileSaveDialog,
    IApplicationActivationManager, IFileSaveDialog, IFolderView, IPersistFolder2, IShellBrowser,
    IShellItem, IShellWindows, IWebBrowserApp, SHChangeNotify, SHCreateItemFromParsingName,
    SHGetKnownFolderPath, SHGetNameFromIDList, ShellExecuteW, ShellWindows, AO_NONE,
    FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FOS_STRICTFILETYPES,
    KNOWN_FOLDER_FLAG, SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SID_STopLevelBrowser,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, ILFree,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, IsWindow, IsWindowVisible, PostMessageW, SendMessageTimeoutW,
    SMTO_ABORTIFHUNG, SW_SHOWNORMAL, WM_APP, WM_CLOSE, WM_COPYDATA,
};

pub const COPYDATA_OPEN_WORKSPACE: usize = 0x4B57_4F50; // "KWOP"
pub const WM_KERKENEZ_SHOW_CONFIGURATOR: u32 = WM_APP + 62;

const PROGID_NAME: &str = "KerkenezWindow.Workspace";
const CTRL_CLASS: &str = "Kerkenez_Controller";

pub struct LaunchHandle {
    pub spawned_pid: Option<u32>,
    child: Option<Child>,
}

impl LaunchHandle {
    pub fn from_child(child: Child) -> Self {
        let pid = child.id();
        Self {
            spawned_pid: if pid != 0 { Some(pid) } else { None },
            child: Some(child),
        }
    }

    pub fn with_pid(pid: Option<u32>) -> Self {
        Self {
            spawned_pid: pid.filter(|&p| p != 0),
            child: None,
        }
    }

    pub fn has_exited(&mut self) -> bool {
        if let Some(ref mut ch) = self.child {
            matches!(ch.try_wait(), Ok(Some(_)) | Err(_))
        } else {
            false
        }
    }
}

pub fn has_no_configurator_arg(args: &[OsString]) -> bool {
    args.iter()
        .skip(1)
        .any(|a| a.to_string_lossy().eq_ignore_ascii_case("--noconfigurator"))
}

pub fn parse_open_workspace_arg(args: &[OsString]) -> Option<PathBuf> {
    let mut idx = 1usize;
    while idx < args.len() {
        let s = args[idx].to_string_lossy();
        if s.eq_ignore_ascii_case("--open") {
            if let Some(next) = args.get(idx + 1) {
                return Some(PathBuf::from(next));
            }
            return None;
        }
        if !s.starts_with('-') {
            let p = PathBuf::from(&args[idx]);
            if p.extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("kwindow"))
                .unwrap_or(false)
            {
                return Some(p);
            }
        }
        idx += 1;
    }
    None
}

pub(crate) fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn to_reg_sz_bytes(s: &str) -> Vec<u8> {
    let w = to_wide_null(s);
    let mut bytes = Vec::with_capacity(w.len() * 2);
    for u in w {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    bytes
}

pub(crate) fn read_reg_sz(root: HKEY, subkey: &str, value_name: Option<&str>) -> Option<String> {
    unsafe {
        let sub_w = to_wide_null(subkey);
        let val_w = value_name.map(to_wide_null);
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            root,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            KEY_READ | KEY_WOW64_64KEY,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
        let val_ptr = val_w
            .as_ref()
            .map(|v| PCWSTR(v.as_ptr()))
            .unwrap_or_else(PCWSTR::null);
        let mut reg_type = REG_VALUE_TYPE::default();
        let mut cb = 0u32;
        let q1 = RegQueryValueExW(hkey, val_ptr, None, Some(&mut reg_type), None, Some(&mut cb));
        if q1.is_err() || reg_type != REG_SZ || cb == 0 {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u8; cb as usize];
        let q2 = RegQueryValueExW(
            hkey,
            val_ptr,
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr()),
            Some(&mut cb),
        );
        let _ = RegCloseKey(hkey);
        if q2.is_err() {
            return None;
        }
        let u16s: Vec<u16> = buf[..(cb as usize).min(buf.len())]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&ch| ch != 0)
            .collect();
        Some(String::from_utf16_lossy(&u16s))
    }
}

pub(crate) fn write_reg_sz(
    root: HKEY,
    subkey: &str,
    value_name: Option<&str>,
    data: &str,
) -> bool {
    unsafe {
        let sub_w = to_wide_null(subkey);
        let val_w = value_name.map(to_wide_null);
        let mut hkey = HKEY::default();
        let res = RegCreateKeyExW(
            root,
            PCWSTR(sub_w.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPEN_CREATE_OPTIONS(0),
            KEY_WRITE | KEY_WOW64_64KEY,
            None,
            &mut hkey,
            None,
        );
        if res.is_err() {
            return false;
        }
        let val_ptr = val_w
            .as_ref()
            .map(|v| PCWSTR(v.as_ptr()))
            .unwrap_or_else(PCWSTR::null);
        let bytes = to_reg_sz_bytes(data);
        let ok = RegSetValueExW(hkey, val_ptr, None, REG_SZ, Some(&bytes)).is_ok();
        let _ = RegCloseKey(hkey);
        ok
    }
}

pub(crate) fn reg_key_exists(root: HKEY, subkey: &str) -> bool {
    unsafe {
        let sub_w = to_wide_null(subkey);
        let mut hkey = HKEY::default();
        let ok = RegOpenKeyExW(
            root,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            KEY_READ | KEY_WOW64_64KEY,
            &mut hkey,
        )
        .is_ok();
        if ok {
            let _ = RegCloseKey(hkey);
        }
        ok
    }
}

pub(crate) fn delete_reg_tree(root: HKEY, subkey: &str) -> bool {
    unsafe {
        let sub_w = to_wide_null(subkey);
        let res = RegDeleteTreeW(root, PCWSTR(sub_w.as_ptr()));
        res.is_ok() || res == ERROR_FILE_NOT_FOUND
    }
}

pub(crate) fn read_hkcu_sz(subkey: &str, value_name: Option<&str>) -> Option<String> {
    read_reg_sz(HKEY_CURRENT_USER, subkey, value_name)
}

pub(crate) fn write_hkcu_sz(subkey: &str, value_name: Option<&str>, data: &str) -> bool {
    write_reg_sz(HKEY_CURRENT_USER, subkey, value_name, data)
}

/// Registers per-user `.kwindow` file association under `HKCU\Software\Classes`
/// so double-clicking a `.kwindow` file in File Explorer launches/forwards to KerkenezWindow.
pub fn ensure_kwindow_file_association() {
    let Ok(exe_path) = std::env::current_exe() else {
        return;
    };
    let exe_str = exe_path.to_string_lossy().to_string();
    let expected_cmd = format!("\"{exe_str}\" --open \"%1\"");
    let expected_icon = format!("{exe_str},0");

    let existing_ext = read_hkcu_sz(r"Software\Classes\.kwindow", None);
    let existing_cmd = read_hkcu_sz(
        r"Software\Classes\KerkenezWindow.Workspace\shell\open\command",
        None,
    );
    let existing_icon = read_hkcu_sz(
        r"Software\Classes\KerkenezWindow.Workspace\DefaultIcon",
        None,
    );
    if existing_ext.as_deref() == Some(PROGID_NAME)
        && existing_cmd.as_deref() == Some(expected_cmd.as_str())
        && existing_icon.as_deref() == Some(expected_icon.as_str())
    {
        return;
    }

    let mut wrote = true;
    wrote &= write_hkcu_sz(r"Software\Classes\.kwindow", None, PROGID_NAME);
    wrote &= write_hkcu_sz(
        r"Software\Classes\.kwindow",
        Some("Content Type"),
        "application/json",
    );
    wrote &= write_hkcu_sz(
        r"Software\Classes\.kwindow",
        Some("PerceivedType"),
        "document",
    );
    wrote &= write_hkcu_sz(
        r"Software\Classes\.kwindow\OpenWithProgids",
        Some(PROGID_NAME),
        "",
    );
    wrote &= write_hkcu_sz(
        &format!(r"Software\Classes\{PROGID_NAME}"),
        None,
        "KerkenezWindow Workspace",
    );
    wrote &= write_hkcu_sz(
        &format!(r"Software\Classes\{PROGID_NAME}\DefaultIcon"),
        None,
        &expected_icon,
    );
    wrote &= write_hkcu_sz(
        &format!(r"Software\Classes\{PROGID_NAME}\shell\open"),
        None,
        "Launch Fused Workspace",
    );
    wrote &= write_hkcu_sz(
        &format!(r"Software\Classes\{PROGID_NAME}\shell\open\command"),
        None,
        &expected_cmd,
    );

    if wrote {
        unsafe {
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        }
    }
}

pub fn forward_open_workspace_to_running_instance(path: &Path) -> bool {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(path)
        }
    });
    let raw = abs.to_string_lossy();
    let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string();

    unsafe {
        let cls_w = to_wide_null(CTRL_CLASS);
        let Ok(ctrl_hwnd) = FindWindowW(PCWSTR(cls_w.as_ptr()), None) else {
            return false;
        };
        if ctrl_hwnd.0.is_null() {
            return false;
        }
        let mut bytes = clean.into_bytes();
        let cds = COPYDATASTRUCT {
            dwData: COPYDATA_OPEN_WORKSPACE,
            cbData: bytes.len() as u32,
            lpData: bytes.as_mut_ptr().cast(),
        };
        let mut res: usize = 0;
        let sent = SendMessageTimeoutW(
            ctrl_hwnd,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM((&cds as *const COPYDATASTRUCT) as isize),
            SMTO_ABORTIFHUNG,
            3000,
            Some(&mut res),
        );
        sent.0 != 0
    }
}

pub fn forward_show_configurator_to_running_instance() -> bool {
    unsafe {
        let cls_w = to_wide_null(CTRL_CLASS);
        let Ok(ctrl_hwnd) = FindWindowW(PCWSTR(cls_w.as_ptr()), None) else {
            return false;
        };
        if ctrl_hwnd.0.is_null() {
            return false;
        }
        PostMessageW(
            Some(ctrl_hwnd),
            WM_KERKENEZ_SHOW_CONFIGURATOR,
            WPARAM(0),
            LPARAM(0),
        )
        .is_ok()
    }
}

pub(crate) const RUN_REG_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub(crate) const RUN_VALUE_NAME: &str = "KerkenezWindow";

pub fn remove_kwindow_file_association() -> bool {
    let mut deleted_any = false;
    let mut all_ok = true;

    unsafe {
        if read_hkcu_sz(r"Software\Classes\.kwindow", None).as_deref() == Some(PROGID_NAME) {
            let ext_w = to_wide_null(r"Software\Classes\.kwindow");
            let res = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(ext_w.as_ptr()));
            if res.is_ok() {
                deleted_any = true;
            } else if res != ERROR_FILE_NOT_FOUND {
                all_ok = false;
            }
        }

        let progid_subkey = format!(r"Software\Classes\{PROGID_NAME}");
        let progid_w = to_wide_null(&progid_subkey);
        let res = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(progid_w.as_ptr()));
        if res.is_ok() {
            deleted_any = true;
        } else if res != ERROR_FILE_NOT_FOUND {
            all_ok = false;
        }

        if deleted_any {
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        }
    }

    all_ok
}

pub fn running_instance_controller_hwnd() -> Option<HWND> {
    unsafe {
        let cls_w = to_wide_null(CTRL_CLASS);
        let hwnd = FindWindowW(PCWSTR(cls_w.as_ptr()), None).ok()?;
        if hwnd.0.is_null() {
            None
        } else {
            Some(hwnd)
        }
    }
}

pub fn request_running_instance_exit() -> bool {
    unsafe {
        let Some(ctrl_hwnd) = running_instance_controller_hwnd() else {
            return true;
        };
        let _ = PostMessageW(Some(ctrl_hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        for _ in 0..30 {
            if !IsWindow(Some(ctrl_hwnd)).as_bool() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        !IsWindow(Some(ctrl_hwnd)).as_bool()
    }
}

pub(crate) fn delete_hkcu_value(subkey: &str, value_name: &str) -> bool {
    unsafe {
        let sub_w = to_wide_null(subkey);
        let val_w = to_wide_null(value_name);
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            KEY_WRITE,
            &mut hkey,
        )
        .is_err()
        {
            return true;
        }
        let res = RegDeleteValueW(hkey, PCWSTR(val_w.as_ptr()));
        let _ = RegCloseKey(hkey);
        res.is_ok() || res == ERROR_FILE_NOT_FOUND
    }
}

fn autostart_command_line() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    Some(format!("\"{}\" --noconfigurator", exe.to_string_lossy()))
}

fn is_run_entry_enabled_in(subkey: &str, value_name: &str) -> bool {
    read_hkcu_sz(subkey, Some(value_name))
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

#[cfg(test)]
fn set_run_entry_in(subkey: &str, value_name: &str, enabled: bool, cmd_line: &str) -> bool {
    if enabled {
        write_hkcu_sz(subkey, Some(value_name), cmd_line)
    } else {
        delete_hkcu_value(subkey, value_name)
    }
}

fn refresh_run_entry_if_enabled_in(subkey: &str, value_name: &str, cmd_line: &str) -> bool {
    if let Some(existing) = read_hkcu_sz(subkey, Some(value_name)) {
        if !existing.trim().is_empty() && existing != cmd_line {
            return write_hkcu_sz(subkey, Some(value_name), cmd_line);
        }
    }
    true
}

pub fn is_legacy_run_entry_enabled() -> bool {
    is_run_entry_enabled_in(RUN_REG_SUBKEY, RUN_VALUE_NAME)
}

pub fn remove_legacy_run_entry() -> bool {
    delete_hkcu_value(RUN_REG_SUBKEY, RUN_VALUE_NAME)
}

pub fn refresh_start_with_windows_path_if_enabled() {
    if let Some(cmd) = autostart_command_line() {
        let _ = refresh_run_entry_if_enabled_in(RUN_REG_SUBKEY, RUN_VALUE_NAME, &cmd);
    }
}

pub fn open_folder_in_explorer(dir: &Path) -> bool {
    let _ = std::fs::create_dir_all(dir);
    let verb_w = to_wide_null("open");
    let path_w = to_wide_null(&dir.to_string_lossy());
    unsafe {
        let res = ShellExecuteW(
            None,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        (res.0 as isize) > 32
    }
}

pub fn show_save_workspace_dialog(suggested_name: &str) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileSaveDialog =
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let filter_name = to_wide_null("Kerkenez Workspace (*.kwindow)");
        let filter_spec = to_wide_null("*.kwindow");
        let filters = [COMDLG_FILTERSPEC {
            pszName: PCWSTR(filter_name.as_ptr()),
            pszSpec: PCWSTR(filter_spec.as_ptr()),
        }];
        let _ = dialog.SetFileTypes(&filters);
        let _ = dialog.SetFileTypeIndex(1);

        let ext_w = to_wide_null("kwindow");
        let _ = dialog.SetDefaultExtension(PCWSTR(ext_w.as_ptr()));

        let clean_name = format!("{}.kwindow", sanitize_filename(suggested_name));
        let fname_w = to_wide_null(&clean_name);
        let _ = dialog.SetFileName(PCWSTR(fname_w.as_ptr()));

        let title_w = to_wide_null("Save Kerkenez Workspace");
        let _ = dialog.SetTitle(PCWSTR(title_w.as_ptr()));
        let _ = dialog.SetOptions(
            FOS_OVERWRITEPROMPT | FOS_PATHMUSTEXIST | FOS_FORCEFILESYSTEM | FOS_STRICTFILETYPES,
        );

        if let Ok(desktop_pwstr) = SHGetKnownFolderPath(&FOLDERID_Desktop, KNOWN_FOLDER_FLAG(0), None)
        {
            if let Ok(folder_item) = SHCreateItemFromParsingName::<_, Option<&IBindCtx>, IShellItem>(
                PCWSTR(desktop_pwstr.0),
                None,
            ) {
                let _ = dialog.SetDefaultFolder(&folder_item);
            }
            CoTaskMemFree(Some(desktop_pwstr.0.cast()));
        }

        if dialog.Show(None).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let out_pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path_str = pwstr_to_string(out_pwstr);
        CoTaskMemFree(Some(out_pwstr.0.cast()));
        if path_str.is_empty() {
            return None;
        }
        let mut pb = PathBuf::from(path_str);
        if pb
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| !e.eq_ignore_ascii_case("kwindow"))
            .unwrap_or(true)
        {
            pb.set_extension("kwindow");
        }
        Some(pb)
    }
}

unsafe fn pwstr_to_string(p: PWSTR) -> String {
    if p.0.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *p.0.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p.0, len))
}

pub fn get_process_full_path(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let Ok(hproc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            hproc,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(hproc);
        if !ok || size == 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..size as usize])
    }
}

pub fn get_process_aumid(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let hproc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut len = 0u32;
        let err = GetApplicationUserModelId(hproc, &mut len, None);
        if err != ERROR_INSUFFICIENT_BUFFER || len == 0 {
            let _ = CloseHandle(hproc);
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        let err2 = GetApplicationUserModelId(hproc, &mut len, Some(PWSTR(buf.as_mut_ptr())));
        let _ = CloseHandle(hproc);
        if err2 != ERROR_SUCCESS || len == 0 {
            return None;
        }
        let s: String = buf[..(len as usize).min(buf.len())]
            .iter()
            .copied()
            .take_while(|&c| c != 0)
            .collect::<Vec<u16>>()
            .into_iter()
            .collect::<Vec<u16>>()
            .pipe_utf16();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }
}

trait PipeUtf16 {
    fn pipe_utf16(self) -> String;
}

impl PipeUtf16 for Vec<u16> {
    fn pipe_utf16(self) -> String {
        String::from_utf16_lossy(&self)
    }
}

pub fn get_window_aumid(hwnd: HWND) -> Option<String> {
    unsafe {
        let mut pid = 0u32;
        windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if let Some(id) = get_process_aumid(pid) {
            return Some(id);
        }
        let cls = get_window_class(hwnd);
        if cls == "ApplicationFrameWindow" {
            let core_w = to_wide_null("Windows.UI.Core.CoreWindow");
            if let Ok(child) =
                FindWindowExW(Some(hwnd), None, PCWSTR(core_w.as_ptr()), None)
            {
                if !child.0.is_null() {
                    let mut cpid = 0u32;
                    windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                        child,
                        Some(&mut cpid),
                    );
                    if let Some(id) = get_process_aumid(cpid) {
                        return Some(id);
                    }
                }
            }
        }
        None
    }
}

unsafe fn find_active_explorer_tab(frame_hwnd: HWND) -> Option<HWND> {
    let tab_cls = to_wide_null("ShellTabWindowClass");
    let mut first: Option<HWND> = None;
    let mut after: Option<HWND> = None;
    while let Ok(child) = FindWindowExW(
        Some(frame_hwnd),
        after,
        PCWSTR(tab_cls.as_ptr()),
        None,
    ) {
        if child.0.is_null() {
            break;
        }
        if first.is_none() {
            first = Some(child);
        }
        if IsWindowVisible(child).as_bool() {
            return Some(child);
        }
        after = Some(child);
    }
    first
}

pub fn capture_explorer_folder_path(hwnd: HWND) -> Option<String> {
    unsafe {
        let sw: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok()?;
        let count = sw.Count().ok()?;
        let active_tab = find_active_explorer_tab(hwnd);
        let mut fallback: Option<String> = None;

        for i in 0..count {
            let var_idx = VARIANT::from(i);
            let Ok(disp) = sw.Item(&var_idx) else {
                continue;
            };
            let Ok(wb) = disp.cast::<IWebBrowserApp>() else {
                continue;
            };
            let Ok(SHANDLE_PTR(wb_hwnd)) = wb.HWND() else {
                continue;
            };
            if wb_hwnd != hwnd.0 as isize {
                continue;
            }

            let mut matched_tab = active_tab.is_none();
            let mut extracted: Option<String> = None;
            if let Ok(sp) = wb.cast::<IServiceProvider>() {
                if let Ok(sb) = sp.QueryService::<IShellBrowser>(&SID_STopLevelBrowser) {
                    if let Some(tab_hwnd) = active_tab {
                        if let Ok(sb_win) = sb.GetWindow() {
                            if sb_win == tab_hwnd {
                                matched_tab = true;
                            }
                        }
                    }
                    if let Ok(view) = sb.QueryActiveShellView() {
                        if let Ok(fv) = view.cast::<IFolderView>() {
                            if let Ok(pf) = fv.GetFolder::<IPersistFolder2>() {
                                if let Ok(pidl) = pf.GetCurFolder() {
                                    if !pidl.is_null() {
                                        if let Ok(pwstr) =
                                            SHGetNameFromIDList(pidl, SIGDN_DESKTOPABSOLUTEPARSING)
                                        {
                                            let s = pwstr_to_string(pwstr);
                                            CoTaskMemFree(Some(pwstr.0.cast()));
                                            if !s.is_empty() {
                                                extracted = Some(s);
                                            }
                                        }
                                        ILFree(Some(pidl));
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if extracted.is_none() {
                if let Ok(url_bstr) = wb.LocationURL() {
                    let url = url_bstr.to_string();
                    extracted = decode_file_url(&url);
                }
            }

            if let Some(path) = extracted {
                if matched_tab {
                    return Some(path);
                }
                if fallback.is_none() {
                    fallback = Some(path);
                }
            }
        }
        fallback
    }
}

pub fn decode_file_url(url: &str) -> Option<String> {
    let raw = url
        .strip_prefix("file:///")
        .or_else(|| url.strip_prefix("FILE:///"))?;
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'/' { b'\\' } else { bytes[i] });
        i += 1;
    }
    let s = String::from_utf8(out).ok()?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn capture_pane_spec(zone_id: usize, hwnd: HWND, pid: u32, title: &str) -> SavedPane {
    let class_name = get_window_class(hwnd);
    let exe_path = get_process_full_path(pid);
    let mut exe_name = get_process_exe_name(pid);
    if exe_name.is_empty() && !exe_path.is_empty() {
        exe_name = exe_path
            .rsplit('\\')
            .next()
            .unwrap_or(&exe_path)
            .to_string();
    }
    let aumid = get_window_aumid(hwnd);

    let (kind, explorer_path) = if class_name == "CabinetWClass" {
        (PaneLaunchKind::Explorer, capture_explorer_folder_path(hwnd))
    } else if class_name == "CASCADIA_HOSTING_WINDOW_CLASS"
        || exe_name.eq_ignore_ascii_case("windowsterminal.exe")
    {
        (PaneLaunchKind::Terminal, None)
    } else if aumid.is_some() {
        (PaneLaunchKind::AppPackage, None)
    } else {
        (PaneLaunchKind::Win32, None)
    };

    SavedPane {
        zone_id,
        kind,
        exe_path,
        exe_name,
        class_name,
        title_hint: title.to_string(),
        args: Vec::new(),
        working_dir: None,
        explorer_path,
        aumid,
    }
}

pub fn format_explorer_arg(explorer_path: Option<&str>) -> Option<String> {
    let raw = explorer_path?.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with("::") {
        return Some(format!("shell:{raw}"));
    }
    if raw.starts_with("shell:") {
        return Some(raw.to_string());
    }
    if Path::new(raw).exists() {
        return Some(raw.to_string());
    }
    None
}

fn activate_aumid(aumid: &str, args: &[String]) -> Option<u32> {
    unsafe {
        if let Ok(mgr) = CoCreateInstance::<_, IApplicationActivationManager>(
            &ApplicationActivationManager,
            None,
            CLSCTX_LOCAL_SERVER,
        ) {
            let aumid_w = to_wide_null(aumid);
            let args_joined = args.join(" ");
            let args_w = to_wide_null(&args_joined);
            let args_pcw = if args_joined.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(args_w.as_ptr())
            };
            if let Ok(pid) = mgr.ActivateApplication(PCWSTR(aumid_w.as_ptr()), args_pcw, AO_NONE) {
                if pid != 0 {
                    return Some(pid);
                }
            }
        }
        let open_w = to_wide_null("open");
        let exp_w = to_wide_null("explorer.exe");
        let target_w = to_wide_null(&format!(r"shell:AppsFolder\{aumid}"));
        let _ = ShellExecuteW(
            None,
            PCWSTR(open_w.as_ptr()),
            PCWSTR(exp_w.as_ptr()),
            PCWSTR(target_w.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        None
    }
}

fn default_win32_new_window_args(pane: &SavedPane) -> Vec<String> {
    if !pane.args.is_empty() {
        return pane.args.clone();
    }
    let lower = pane.exe_name.to_ascii_lowercase();
    match lower.as_str() {
        "firefox.exe" | "librewolf.exe" | "waterfox.exe" | "zen.exe" => {
            vec!["-new-window".to_string()]
        }
        "chrome.exe" | "msedge.exe" | "brave.exe" | "vivaldi.exe" | "opera.exe"
        | "code.exe" | "code - insiders.exe" | "cursor.exe" | "antigravity.exe"
        | "windsurf.exe" => {
            vec!["--new-window".to_string()]
        }
        _ => Vec::new(),
    }
}

pub fn launch_saved_pane(pane: &SavedPane) -> LaunchHandle {
    match pane.kind {
        PaneLaunchKind::Explorer => {
            let mut cmd = Command::new("explorer.exe");
            if let Some(arg) = format_explorer_arg(pane.explorer_path.as_deref()) {
                cmd.arg(arg);
            }
            match cmd.spawn() {
                Ok(child) => LaunchHandle::from_child(child),
                Err(_) => LaunchHandle::with_pid(None),
            }
        }
        PaneLaunchKind::Terminal => {
            let mut cmd = Command::new("wt.exe");
            cmd.args(["-w", "new"]);
            if !pane.args.is_empty() {
                cmd.args(&pane.args);
            }
            if let Some(ref wd) = pane.working_dir {
                if !wd.is_empty() && Path::new(wd).exists() {
                    cmd.current_dir(wd);
                }
            }
            if let Ok(child) = cmd.spawn() {
                return LaunchHandle::from_child(child);
            }
            if let Some(ref aumid) = pane.aumid {
                return LaunchHandle::with_pid(activate_aumid(aumid, &pane.args));
            }
            LaunchHandle::with_pid(None)
        }
        PaneLaunchKind::AppPackage => {
            if let Some(ref aumid) = pane.aumid {
                if aumid.to_ascii_lowercase().contains("windowsnotepad") && pane.args.is_empty() {
                    if let Ok(child) = Command::new("notepad.exe").spawn() {
                        return LaunchHandle::from_child(child);
                    }
                }
                return LaunchHandle::with_pid(activate_aumid(aumid, &pane.args));
            }
            if !pane.exe_path.is_empty() {
                if let Ok(child) = Command::new(&pane.exe_path).args(&pane.args).spawn() {
                    return LaunchHandle::from_child(child);
                }
            }
            LaunchHandle::with_pid(None)
        }
        PaneLaunchKind::Win32 => {
            let args = default_win32_new_window_args(pane);
            let target = if !pane.exe_path.is_empty() && Path::new(&pane.exe_path).exists() {
                pane.exe_path.as_str()
            } else if !pane.exe_name.is_empty() {
                pane.exe_name.as_str()
            } else {
                return LaunchHandle::with_pid(None);
            };

            let mut cmd = Command::new(target);
            if !args.is_empty() {
                cmd.args(&args);
            }
            if let Some(ref wd) = pane.working_dir {
                if !wd.is_empty() && Path::new(wd).exists() {
                    cmd.current_dir(wd);
                }
            }
            if let Ok(child) = cmd.spawn() {
                return LaunchHandle::from_child(child);
            }
            unsafe {
                let open_w = to_wide_null("open");
                let file_w = to_wide_null(target);
                let args_joined = args.join(" ");
                let args_w = to_wide_null(&args_joined);
                let args_pcw = if args_joined.is_empty() {
                    PCWSTR::null()
                } else {
                    PCWSTR(args_w.as_ptr())
                };
                let _ = ShellExecuteW(
                    None,
                    PCWSTR(open_w.as_ptr()),
                    PCWSTR(file_w.as_ptr()),
                    args_pcw,
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                );
            }
            if let Some(ref aumid) = pane.aumid {
                return LaunchHandle::with_pid(activate_aumid(aumid, &args));
            }
            LaunchHandle::with_pid(None)
        }
    }
}

pub fn paths_roughly_equal(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        s.trim()
            .trim_end_matches(['\\', '/'])
            .replace('/', "\\")
            .to_ascii_lowercase()
    };
    let na = norm(a);
    let nb = norm(b);
    !na.is_empty() && na == nb
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_file_url_handles_spaces_and_unicode() {
        assert_eq!(
            decode_file_url("file:///C:/Users/Example/My%20Projects/Test%2B1").as_deref(),
            Some(r"C:\Users\Example\My Projects\Test+1")
        );
        assert_eq!(decode_file_url("https://example.com"), None);
    }

    #[test]
    fn format_explorer_arg_handles_virtual_guids_and_paths() {
        assert_eq!(
            format_explorer_arg(Some("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}")).as_deref(),
            Some("shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}")
        );
        assert_eq!(
            format_explorer_arg(Some("shell:Downloads")).as_deref(),
            Some("shell:Downloads")
        );
        assert_eq!(format_explorer_arg(Some("")), None);
        assert_eq!(format_explorer_arg(None), None);
    }

    #[test]
    fn parse_open_workspace_arg_handles_flag_and_positional() {
        let a = vec![
            OsString::from("KerkenezWindow.exe"),
            OsString::from("--open"),
            OsString::from(r"C:\Temp\dev.kwindow"),
        ];
        assert_eq!(
            parse_open_workspace_arg(&a),
            Some(PathBuf::from(r"C:\Temp\dev.kwindow"))
        );

        let b = vec![
            OsString::from("KerkenezWindow.exe"),
            OsString::from(r"D:\Workspaces\Stack.KWINDOW"),
        ];
        assert_eq!(
            parse_open_workspace_arg(&b),
            Some(PathBuf::from(r"D:\Workspaces\Stack.KWINDOW"))
        );

        let c = vec![
            OsString::from("KerkenezWindow.exe"),
            OsString::from("--self-test"),
        ];
        assert_eq!(parse_open_workspace_arg(&c), None);
    }

    #[test]
    fn has_no_configurator_arg_matches_case_insensitively() {
        assert!(!has_no_configurator_arg(&[OsString::from("KerkenezWindow.exe")]));
        assert!(has_no_configurator_arg(&[
            OsString::from("KerkenezWindow.exe"),
            OsString::from("--noconfigurator"),
        ]));
        assert!(has_no_configurator_arg(&[
            OsString::from("KerkenezWindow.exe"),
            OsString::from("--NoConfigurator"),
        ]));
    }

    #[test]
    fn start_with_windows_run_entry_create_retarget_and_delete() {
        let subkey = r"Software\KerkenezWindow_RunUnitTest";
        let val = "KerkenezWindowTest";
        let _ = delete_hkcu_value(subkey, val);
        assert!(!is_run_entry_enabled_in(subkey, val));

        assert!(set_run_entry_in(
            subkey,
            val,
            true,
            r#""C:\Old\KerkenezWindow.exe" --noconfigurator"#
        ));
        assert!(is_run_entry_enabled_in(subkey, val));
        assert_eq!(
            read_hkcu_sz(subkey, Some(val)).as_deref(),
            Some(r#""C:\Old\KerkenezWindow.exe" --noconfigurator"#)
        );

        assert!(refresh_run_entry_if_enabled_in(
            subkey,
            val,
            r#""C:\New\KerkenezWindow.exe" --noconfigurator"#
        ));
        assert_eq!(
            read_hkcu_sz(subkey, Some(val)).as_deref(),
            Some(r#""C:\New\KerkenezWindow.exe" --noconfigurator"#)
        );

        assert!(set_run_entry_in(subkey, val, false, ""));
        assert!(!is_run_entry_enabled_in(subkey, val));
        assert!(set_run_entry_in(subkey, val, false, ""));

        unsafe {
            use windows::Win32::System::Registry::RegDeleteKeyW;
            let k = to_wide_null(subkey);
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()));
        }
    }
}
