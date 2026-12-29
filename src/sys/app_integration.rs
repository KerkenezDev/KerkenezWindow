use crate::sys::elevation::{current_user_sid_string, is_process_elevated, is_window_accessible};
use crate::sys::workspace_os::{
    delete_hkcu_value, delete_reg_tree, ensure_kwindow_file_association,
    is_legacy_run_entry_enabled, paths_roughly_equal, read_reg_sz,
    refresh_start_with_windows_path_if_enabled, reg_key_exists, remove_kwindow_file_association,
    remove_legacy_run_entry, request_running_instance_exit, running_instance_controller_hwnd,
    to_wide_null, write_reg_sz, RUN_REG_SUBKEY, RUN_VALUE_NAME,
};
use std::ffi::OsString;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_CANCELLED, RPC_E_CHANGED_MODE, S_FALSE, S_OK,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, KEY_WRITE, REG_DWORD,
    REG_OPEN_CREATE_OPTIONS, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Programs,
    FOLDERID_PublicDesktop, IShellLinkW, SHGetKnownFolderPath, ShellLink, KNOWN_FOLDER_FLAG,
    SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SLGP_RAWPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO, SW_HIDE,
};

pub const UNINSTALL_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\KerkenezWindow";
pub const DISPLAY_NAME: &str = "Kerkenez Window";
pub const PUBLISHER: &str = "KerkenezDev";
pub const URL_INFO_ABOUT: &str = "https://github.com/KerkenezDev/KerkenezWindow";
pub const HELP_LINK: &str = "https://github.com/KerkenezDev/KerkenezWindow/issues";
pub const START_MENU_VENDOR_FOLDER: &str = "Kerkenez";
pub const SHORTCUT_FILENAME: &str = "Kerkenez Window.lnk";
const SHORTCUT_DESCRIPTION: &str =
    "Kerkenez Window — Native Fused Window Groups & 3D Cursor Bridge";

pub const STARTUP_TASK_NAME: &str = "KerkenezWindow";
pub const STARTUP_TASK_ARGS: &str = "--noconfigurator";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const LEGACY_START_MENU_REL_PATHS: &[&str] = &[
    "Kerkenez Window.lnk",
    "KerkenezWindow.lnk",
    r"Kerkenez\KerkenezWindow.lnk",
];
const LEGACY_DESKTOP_FILES: &[&str] = &["KerkenezWindow.lnk"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutStatus {
    pub start_menu_exists: bool,
    pub desktop_exists: bool,
}

impl ShortcutStatus {
    pub fn both_exist(self) -> bool {
        self.start_menu_exists && self.desktop_exists
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutInstallReport {
    pub start_menu_ok: bool,
    pub desktop_ok: bool,
    pub already_existed: bool,
}

impl ShortcutInstallReport {
    pub fn all_ok(self) -> bool {
        self.start_menu_ok && self.desktop_ok
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupTaskInfo {
    pub command: String,
    pub arguments: String,
    pub working_dir: String,
    pub highest_available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupTaskState {
    Missing,
    Present(StartupTaskInfo),
    PresentAccessDenied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupChangeResult {
    EnabledTask,
    Disabled,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperCliAction {
    InstallStartupTask { user_sid: Option<String> },
    RemoveStartupTask,
    UninstallMachineCleanup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ElevatedRunResult {
    Ok,
    Cancelled,
    Failed,
}

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let should_uninit = hr == S_OK || hr == S_FALSE;
        // RPC_E_CHANGED_MODE means COM is already initialized on this thread (e.g., MTA in tests).
        let _ = RPC_E_CHANGED_MODE;
        Self { should_uninit }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path
    }
}

fn normalized_current_exe() -> Option<PathBuf> {
    std::env::current_exe().ok().map(strip_verbatim_prefix)
}

fn install_dir_string(exe_path: &Path) -> String {
    let Some(parent) = exe_path.parent() else {
        return String::new();
    };
    let s = parent.to_string_lossy().to_string();
    // Preserve root drive like "C:\" while trimming trailing slash on normal folders.
    if s.len() > 3 && (s.ends_with('\\') || s.ends_with('/')) {
        s.trim_end_matches(['\\', '/']).to_string()
    } else {
        s
    }
}

fn normalize_dir_for_prefix(s: &str) -> String {
    s.trim()
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_ascii_lowercase()
}

pub(crate) fn is_path_under_any_root(exe_path: &Path, roots: &[String]) -> bool {
    let exe_norm = normalize_dir_for_prefix(&exe_path.to_string_lossy());
    if exe_norm.is_empty() {
        return false;
    }
    for root in roots {
        let r = normalize_dir_for_prefix(root);
        if r.is_empty() {
            continue;
        }
        if exe_norm == r {
            return true;
        }
        if exe_norm.starts_with(&r) {
            if let Some(next_ch) = exe_norm.as_bytes().get(r.len()) {
                if *next_ch == b'\\' {
                    return true;
                }
            }
        }
    }
    false
}

/// Returns `true` when `exe_path` resides under a machine-wide `Program Files` directory.
pub fn is_machine_wide_install_path(exe_path: &Path) -> bool {
    let mut roots: Vec<String> = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
        if let Ok(v) = std::env::var(var) {
            if !v.trim().is_empty() {
                roots.push(v);
            }
        }
    }
    roots.push(r"C:\Program Files".to_string());
    roots.push(r"C:\Program Files (x86)".to_string());
    is_path_under_any_root(exe_path, &roots)
}

fn civil_from_days(days_since_unix_epoch: i64) -> (i32, u32, u32) {
    // Howard Hinnant's civil_from_days algorithm (UTC).
    let z = days_since_unix_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year as i32, m as u32, d as u32)
}

fn current_yyyymmdd() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}{m:02}{d:02}")
}

fn parse_major_minor(version: &str) -> (u32, u32) {
    let clean = version.trim().trim_start_matches(['v', 'V']);
    let core = clean.split('-').next().unwrap_or(clean);
    let mut parts = core.split('.');
    let major = parts
        .next()
        .and_then(|p| p.parse::<u32>().ok())
        .unwrap_or(0);
    let minor = parts
        .next()
        .and_then(|p| p.parse::<u32>().ok())
        .unwrap_or(0);
    (major, minor)
}

fn read_reg_dword(root: HKEY, subkey: &str, value_name: &str) -> Option<u32> {
    unsafe {
        let sub_w = to_wide_null(subkey);
        let val_w = to_wide_null(value_name);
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
        let mut data: u32 = 0;
        let mut cb = std::mem::size_of::<u32>() as u32;
        let mut reg_type = REG_VALUE_TYPE::default();
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut reg_type),
            Some((&mut data as *mut u32).cast()),
            Some(&mut cb),
        )
        .is_ok()
            && reg_type == REG_DWORD;
        let _ = RegCloseKey(hkey);
        if ok {
            Some(data)
        } else {
            None
        }
    }
}

fn write_reg_dword(root: HKEY, subkey: &str, value_name: &str, data: u32) -> bool {
    unsafe {
        let sub_w = to_wide_null(subkey);
        let val_w = to_wide_null(value_name);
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
        let bytes = data.to_le_bytes();
        let ok = RegSetValueExW(hkey, PCWSTR(val_w.as_ptr()), None, REG_DWORD, Some(&bytes)).is_ok();
        let _ = RegCloseKey(hkey);
        ok
    }
}

fn ensure_reg_sz_if_changed(root: HKEY, subkey: &str, value_name: &str, expected: &str) -> bool {
    if read_reg_sz(root, subkey, Some(value_name)).as_deref() == Some(expected) {
        return true;
    }
    write_reg_sz(root, subkey, Some(value_name), expected)
}

fn ensure_reg_dword_if_changed(root: HKEY, subkey: &str, value_name: &str, expected: u32) -> bool {
    if read_reg_dword(root, subkey, value_name) == Some(expected) {
        return true;
    }
    write_reg_dword(root, subkey, value_name, expected)
}

fn estimated_size_kb(exe_path: &Path) -> u32 {
    fs::metadata(exe_path)
        .map(|m| ((m.len().saturating_add(1023)) / 1024).max(1) as u32)
        .unwrap_or(1024)
}

pub(crate) fn ensure_uninstall_registration_in_hive(
    root: HKEY,
    subkey: &str,
    exe_path: &Path,
    version: &str,
    fallback_install_date: Option<&str>,
) -> bool {
    let exe_str = exe_path.to_string_lossy().to_string();
    let install_dir = install_dir_string(exe_path);
    let display_icon = format!("{exe_str},0");
    let uninstall_str = format!("\"{exe_str}\" --uninstall");
    let quiet_uninstall_str = format!("\"{exe_str}\" --uninstall --quiet");
    let (major, minor) = parse_major_minor(version);
    let size_kb = estimated_size_kb(exe_path);

    let mut ok = true;
    ok &= ensure_reg_sz_if_changed(root, subkey, "DisplayName", DISPLAY_NAME);
    ok &= ensure_reg_sz_if_changed(root, subkey, "DisplayVersion", version);
    ok &= ensure_reg_sz_if_changed(root, subkey, "Publisher", PUBLISHER);
    ok &= ensure_reg_sz_if_changed(root, subkey, "InstallLocation", &install_dir);
    ok &= ensure_reg_sz_if_changed(root, subkey, "DisplayIcon", &display_icon);
    ok &= ensure_reg_sz_if_changed(root, subkey, "UninstallString", &uninstall_str);
    ok &= ensure_reg_sz_if_changed(root, subkey, "QuietUninstallString", &quiet_uninstall_str);
    ok &= ensure_reg_sz_if_changed(root, subkey, "URLInfoAbout", URL_INFO_ABOUT);
    ok &= ensure_reg_sz_if_changed(root, subkey, "HelpLink", HELP_LINK);

    // Preserve existing InstallDate on auto-heal; migrate from stale hive or write today's date.
    let has_install_date = read_reg_sz(root, subkey, Some("InstallDate"))
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if !has_install_date {
        let date = fallback_install_date
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(current_yyyymmdd);
        ok &= write_reg_sz(root, subkey, Some("InstallDate"), &date);
    }

    ok &= ensure_reg_dword_if_changed(root, subkey, "NoModify", 1);
    ok &= ensure_reg_dword_if_changed(root, subkey, "NoRepair", 1);
    ok &= ensure_reg_dword_if_changed(root, subkey, "MajorVersion", major);
    ok &= ensure_reg_dword_if_changed(root, subkey, "MinorVersion", minor);
    ok &= ensure_reg_dword_if_changed(root, subkey, "EstimatedSize", size_kb);
    ok
}

pub(crate) fn ensure_uninstall_registration_with_migration(
    primary_root: HKEY,
    primary_subkey: &str,
    stale_root: HKEY,
    stale_subkey: &str,
    exe_path: &Path,
    version: &str,
) -> bool {
    let migrated_date = read_reg_sz(stale_root, stale_subkey, Some("InstallDate"));
    let ok = ensure_uninstall_registration_in_hive(
        primary_root,
        primary_subkey,
        exe_path,
        version,
        migrated_date.as_deref(),
    );
    if ok && reg_key_exists(stale_root, stale_subkey) {
        let _ = delete_reg_tree(stale_root, stale_subkey);
    }
    ok
}

/// Registers and auto-heals the authoritative Uninstall key (`HKLM` for elevated machine-wide
/// `Program Files` installs, falling back cleanly to `HKCU` for per-user or non-elevated runs),
/// and cleans up any stale entry in the opposite hive when permitted.
pub fn ensure_uninstall_registration() -> bool {
    let Some(exe_path) = normalized_current_exe() else {
        return false;
    };
    let version = env!("CARGO_PKG_VERSION");
    let machine_path = is_machine_wide_install_path(&exe_path);
    let elevated = is_process_elevated();

    if machine_path {
        if elevated {
            ensure_uninstall_registration_with_migration(
                HKEY_LOCAL_MACHINE,
                UNINSTALL_SUBKEY,
                HKEY_CURRENT_USER,
                UNINSTALL_SUBKEY,
                &exe_path,
                version,
            )
        } else if reg_key_exists(HKEY_LOCAL_MACHINE, UNINSTALL_SUBKEY) {
            // HKLM entry already exists and we are non-elevated; avoid creating a duplicate HKCU key.
            true
        } else {
            ensure_uninstall_registration_in_hive(
                HKEY_CURRENT_USER,
                UNINSTALL_SUBKEY,
                &exe_path,
                version,
                None,
            )
        }
    } else if elevated {
        ensure_uninstall_registration_with_migration(
            HKEY_CURRENT_USER,
            UNINSTALL_SUBKEY,
            HKEY_LOCAL_MACHINE,
            UNINSTALL_SUBKEY,
            &exe_path,
            version,
        )
    } else {
        let fallback_date = read_reg_sz(HKEY_LOCAL_MACHINE, UNINSTALL_SUBKEY, Some("InstallDate"));
        ensure_uninstall_registration_in_hive(
            HKEY_CURRENT_USER,
            UNINSTALL_SUBKEY,
            &exe_path,
            version,
            fallback_date.as_deref(),
        )
    }
}

// ---------------------------------------------------------------------------
// Task Scheduler Elevated Logon Startup (RunLevel=HighestAvailable)
// ---------------------------------------------------------------------------

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn xml_unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let rest = &xml[start..];
    let end = rest.find(&close)?;
    Some(xml_unescape(rest[..end].trim()))
}

pub(crate) fn build_startup_task_xml(
    exe_path: &Path,
    user_id: &str,
    highest_available: bool,
) -> String {
    let exe_esc = xml_escape(&exe_path.to_string_lossy());
    let args_esc = xml_escape(STARTUP_TASK_ARGS);
    let wd_esc = xml_escape(&install_dir_string(exe_path));
    let user_esc = xml_escape(user_id);
    let run_level = if highest_available {
        "HighestAvailable"
    } else {
        "LeastPrivilege"
    };

    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Start Kerkenez Window silently at logon with elevated privileges.</Description>
    <Author>KerkenezDev</Author>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user_esc}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user_esc}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>{run_level}</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>false</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe_esc}</Command>
      <Arguments>{args_esc}</Arguments>
      <WorkingDirectory>{wd_esc}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#
    )
}

pub(crate) fn encode_utf16le_bom(s: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(2 + s.len() * 2);
    bytes.push(0xFF);
    bytes.push(0xFE);
    for unit in s.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

fn decode_schtasks_output(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    if bytes.len() >= 4 && bytes[1] == 0 && bytes[3] == 0 {
        let u16s: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

pub(crate) fn parse_startup_task_xml(xml: &str) -> Option<StartupTaskInfo> {
    let command = extract_xml_tag(xml, "Command")?;
    let arguments = extract_xml_tag(xml, "Arguments").unwrap_or_default();
    let working_dir = extract_xml_tag(xml, "WorkingDirectory").unwrap_or_default();
    let run_level = extract_xml_tag(xml, "RunLevel").unwrap_or_default();
    let highest_available = run_level.eq_ignore_ascii_case("HighestAvailable");
    Some(StartupTaskInfo {
        command,
        arguments,
        working_dir,
        highest_available,
    })
}

pub(crate) fn startup_task_needs_heal(info: &StartupTaskInfo, exe_path: &Path) -> bool {
    let expected_exe = exe_path.to_string_lossy();
    let expected_dir = install_dir_string(exe_path);
    !info.highest_available
        || !shortcut_paths_equal(&info.command, &expected_exe)
        || !shortcut_paths_equal(&info.working_dir, &expected_dir)
        || !info.arguments.trim().eq_ignore_ascii_case(STARTUP_TASK_ARGS)
}

fn run_schtasks(args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new("schtasks.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
}

pub fn query_startup_task_by_name(task_name: &str) -> StartupTaskState {
    let Ok(out) = run_schtasks(&["/Query", "/TN", task_name, "/XML"]) else {
        return StartupTaskState::Missing;
    };
    if out.status.success() {
        let xml = decode_schtasks_output(&out.stdout);
        return match parse_startup_task_xml(&xml) {
            Some(info) => StartupTaskState::Present(info),
            None => StartupTaskState::Present(StartupTaskInfo {
                command: String::new(),
                arguments: String::new(),
                working_dir: String::new(),
                highest_available: false,
            }),
        };
    }
    let err = decode_schtasks_output(&out.stderr).to_ascii_lowercase();
    if err.contains("access is denied") {
        StartupTaskState::PresentAccessDenied
    } else {
        StartupTaskState::Missing
    }
}

pub fn create_startup_task_by_name(
    task_name: &str,
    exe_path: &Path,
    user_id: &str,
    highest_available: bool,
) -> bool {
    let xml = build_startup_task_xml(exe_path, user_id, highest_available);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = std::env::temp_dir().join(format!(
        "kerkenez_task_{}_{nanos}.xml",
        std::process::id()
    ));
    if fs::write(&tmp_path, encode_utf16le_bom(&xml)).is_err() {
        return false;
    }
    let tmp_str = tmp_path.to_string_lossy().to_string();
    let res = run_schtasks(&["/Create", "/TN", task_name, "/XML", &tmp_str, "/F"]);
    let _ = fs::remove_file(&tmp_path);
    matches!(res, Ok(out) if out.status.success())
}

pub fn delete_startup_task_by_name(task_name: &str) -> bool {
    let Ok(out) = run_schtasks(&["/Delete", "/TN", task_name, "/F"]) else {
        return false;
    };
    if out.status.success() {
        return true;
    }
    let err = decode_schtasks_output(&out.stderr).to_ascii_lowercase();
    err.contains("cannot find") || err.contains("does not exist")
}

fn run_self_elevated(args: &str) -> ElevatedRunResult {
    let Some(exe_path) = normalized_current_exe() else {
        return ElevatedRunResult::Failed;
    };
    let verb_w = to_wide_null("runas");
    let file_w = to_wide_null(&exe_path.to_string_lossy());
    let args_w = to_wide_null(args);

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb_w.as_ptr()),
        lpFile: PCWSTR(file_w.as_ptr()),
        lpParameters: PCWSTR(args_w.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    unsafe {
        if ShellExecuteExW(&mut sei).is_err() {
            return if GetLastError() == ERROR_CANCELLED {
                ElevatedRunResult::Cancelled
            } else {
                ElevatedRunResult::Failed
            };
        }
        if sei.hProcess.0.is_null() {
            return ElevatedRunResult::Ok;
        }
        let _ = WaitForSingleObject(sei.hProcess, INFINITE);
        let mut exit_code: u32 = 1;
        let got_code = GetExitCodeProcess(sei.hProcess, &mut exit_code).is_ok();
        let _ = CloseHandle(sei.hProcess);
        if got_code && exit_code == 0 {
            ElevatedRunResult::Ok
        } else {
            ElevatedRunResult::Failed
        }
    }
}

pub fn is_start_with_windows_enabled() -> bool {
    !matches!(
        query_startup_task_by_name(STARTUP_TASK_NAME),
        StartupTaskState::Missing
    ) || is_legacy_run_entry_enabled()
}

pub fn set_start_with_windows_elevated(enabled: bool) -> StartupChangeResult {
    if enabled {
        let Some(exe_path) = normalized_current_exe() else {
            return StartupChangeResult::Failed;
        };
        let Some(user_sid) = current_user_sid_string() else {
            return StartupChangeResult::Failed;
        };

        if is_process_elevated() {
            if create_startup_task_by_name(STARTUP_TASK_NAME, &exe_path, &user_sid, true) {
                let _ = remove_legacy_run_entry();
                StartupChangeResult::EnabledTask
            } else {
                StartupChangeResult::Failed
            }
        } else {
            let args = format!("--install-startup-task --user-sid \"{user_sid}\"");
            match run_self_elevated(&args) {
                ElevatedRunResult::Ok => {
                    let _ = remove_legacy_run_entry();
                    StartupChangeResult::EnabledTask
                }
                ElevatedRunResult::Cancelled => StartupChangeResult::Cancelled,
                ElevatedRunResult::Failed => StartupChangeResult::Failed,
            }
        }
    } else {
        let _ = remove_legacy_run_entry();
        if matches!(
            query_startup_task_by_name(STARTUP_TASK_NAME),
            StartupTaskState::Missing
        ) {
            return StartupChangeResult::Disabled;
        }
        if is_process_elevated() {
            if delete_startup_task_by_name(STARTUP_TASK_NAME) {
                StartupChangeResult::Disabled
            } else {
                StartupChangeResult::Failed
            }
        } else {
            match run_self_elevated("--remove-startup-task") {
                ElevatedRunResult::Ok => StartupChangeResult::Disabled,
                ElevatedRunResult::Cancelled => StartupChangeResult::Cancelled,
                ElevatedRunResult::Failed => StartupChangeResult::Failed,
            }
        }
    }
}

/// Silently auto-heals or upgrades startup registration on launch (never triggers a UAC prompt).
pub fn heal_startup_on_launch() {
    let Some(exe_path) = normalized_current_exe() else {
        return;
    };
    let task_state = query_startup_task_by_name(STARTUP_TASK_NAME);
    if is_process_elevated() {
        match task_state {
            StartupTaskState::Present(info) => {
                if startup_task_needs_heal(&info, &exe_path) {
                    if let Some(user_sid) = current_user_sid_string() {
                        let _ = create_startup_task_by_name(
                            STARTUP_TASK_NAME,
                            &exe_path,
                            &user_sid,
                            true,
                        );
                    }
                }
                let _ = remove_legacy_run_entry();
            }
            StartupTaskState::PresentAccessDenied => {}
            StartupTaskState::Missing => {
                // Auto-upgrade legacy HKCU\...\Run entry to elevated Task Scheduler task.
                if is_legacy_run_entry_enabled() {
                    if let Some(user_sid) = current_user_sid_string() {
                        if create_startup_task_by_name(
                            STARTUP_TASK_NAME,
                            &exe_path,
                            &user_sid,
                            true,
                        ) {
                            let _ = remove_legacy_run_entry();
                        }
                    }
                }
            }
        }
    } else {
        match task_state {
            StartupTaskState::Present(_) | StartupTaskState::PresentAccessDenied => {
                // Task Scheduler already manages elevated logon startup; drop redundant legacy Run entry.
                let _ = remove_legacy_run_entry();
            }
            StartupTaskState::Missing => {
                refresh_start_with_windows_path_if_enabled();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Start Menu & Desktop Shortcuts (Per-User & Machine-Wide)
// ---------------------------------------------------------------------------

unsafe fn known_folder_path(folder_id: &windows::core::GUID) -> Option<PathBuf> {
    let pwstr = SHGetKnownFolderPath(folder_id, KNOWN_FOLDER_FLAG(0), None).ok()?;
    let mut len = 0usize;
    while *pwstr.0.add(len) != 0 {
        len += 1;
    }
    let s = String::from_utf16_lossy(std::slice::from_raw_parts(pwstr.0, len));
    CoTaskMemFree(Some(pwstr.0.cast()));
    if s.trim().is_empty() {
        None
    } else {
        Some(PathBuf::from(s))
    }
}

pub fn resolve_start_menu_programs_dir() -> Option<PathBuf> {
    unsafe {
        if let Some(p) = known_folder_path(&FOLDERID_Programs) {
            return Some(p);
        }
    }
    std::env::var_os("APPDATA").map(|appdata| {
        PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
    })
}

pub fn resolve_desktop_dir() -> Option<PathBuf> {
    unsafe {
        if let Some(p) = known_folder_path(&FOLDERID_Desktop) {
            return Some(p);
        }
    }
    std::env::var_os("USERPROFILE").map(|profile| PathBuf::from(profile).join("Desktop"))
}

pub fn resolve_common_programs_dir() -> Option<PathBuf> {
    unsafe {
        if let Some(p) = known_folder_path(&FOLDERID_CommonPrograms) {
            return Some(p);
        }
    }
    std::env::var_os("ProgramData").map(|pd| {
        PathBuf::from(pd)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
    })
}

pub fn resolve_public_desktop_dir() -> Option<PathBuf> {
    unsafe {
        if let Some(p) = known_folder_path(&FOLDERID_PublicDesktop) {
            return Some(p);
        }
    }
    std::env::var_os("PUBLIC").map(|pubdir| PathBuf::from(pubdir).join("Desktop"))
}

fn canonical_start_menu_path(programs_dir: &Path) -> PathBuf {
    programs_dir
        .join(START_MENU_VENDOR_FOLDER)
        .join(SHORTCUT_FILENAME)
}

fn canonical_desktop_path(desktop_dir: &Path) -> PathBuf {
    desktop_dir.join(SHORTCUT_FILENAME)
}

fn any_shortcut_exists_in(programs_dir: &Path, desktop_dir: &Path) -> bool {
    canonical_start_menu_path(programs_dir).is_file()
        || canonical_desktop_path(desktop_dir).is_file()
        || LEGACY_START_MENU_REL_PATHS
            .iter()
            .any(|rel| programs_dir.join(rel).is_file())
        || LEGACY_DESKTOP_FILES
            .iter()
            .any(|f| desktop_dir.join(f).is_file())
}

fn utf16_buf_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

pub(crate) fn read_shortcut_info(lnk_path: &Path) -> Option<(String, String, String, i32, String)> {
    let _com = ComGuard::init();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        let path_w = to_wide_null(&lnk_path.to_string_lossy());
        persist.Load(PCWSTR(path_w.as_ptr()), STGM_READ).ok()?;

        let mut target_buf = [0u16; 1024];
        link.GetPath(&mut target_buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
            .ok()?;
        let target = utf16_buf_to_string(&target_buf);

        let mut wd_buf = [0u16; 1024];
        link.GetWorkingDirectory(&mut wd_buf).ok()?;
        let work_dir = utf16_buf_to_string(&wd_buf);

        let mut icon_buf = [0u16; 1024];
        let mut icon_index: i32 = 0;
        link.GetIconLocation(&mut icon_buf, &mut icon_index).ok()?;
        let icon_path = utf16_buf_to_string(&icon_buf);

        let mut args_buf = [0u16; 1024];
        link.GetArguments(&mut args_buf).ok()?;
        let args = utf16_buf_to_string(&args_buf);

        Some((target, work_dir, icon_path, icon_index, args))
    }
}

pub(crate) fn write_shortcut(lnk_path: &Path, exe_path: &Path) -> bool {
    if let Some(parent) = lnk_path.parent() {
        if fs::create_dir_all(parent).is_err() {
            return false;
        }
    }
    let _com = ComGuard::init();
    let exe_str = exe_path.to_string_lossy().to_string();
    let work_dir = install_dir_string(exe_path);

    unsafe {
        let Ok(link) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER)
        else {
            return false;
        };
        let exe_w = to_wide_null(&exe_str);
        let wd_w = to_wide_null(&work_dir);
        let args_w = to_wide_null("");
        let desc_w = to_wide_null(SHORTCUT_DESCRIPTION);
        let lnk_w = to_wide_null(&lnk_path.to_string_lossy());

        if link.SetPath(PCWSTR(exe_w.as_ptr())).is_err() {
            return false;
        }
        let _ = link.SetWorkingDirectory(PCWSTR(wd_w.as_ptr()));
        let _ = link.SetIconLocation(PCWSTR(exe_w.as_ptr()), 0);
        let _ = link.SetArguments(PCWSTR(args_w.as_ptr()));
        let _ = link.SetDescription(PCWSTR(desc_w.as_ptr()));

        let Ok(persist) = link.cast::<IPersistFile>() else {
            return false;
        };
        persist.Save(PCWSTR(lnk_w.as_ptr()), true).is_ok()
    }
}

fn canonical_path_string(p: &str) -> String {
    let trimmed = p.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(canon) = fs::canonicalize(trimmed) {
        strip_verbatim_prefix(canon).to_string_lossy().to_string()
    } else {
        trimmed.to_string()
    }
}

fn shortcut_paths_equal(a: &str, b: &str) -> bool {
    if paths_roughly_equal(a, b) {
        return true;
    }
    let ca = canonical_path_string(a);
    let cb = canonical_path_string(b);
    paths_roughly_equal(&ca, &cb)
}

fn shortcut_needs_heal(lnk_path: &Path, exe_path: &Path) -> bool {
    let Some((target, work_dir, icon_path, icon_index, args)) = read_shortcut_info(lnk_path) else {
        return true;
    };
    let expected_exe = exe_path.to_string_lossy();
    let expected_dir = install_dir_string(exe_path);
    !shortcut_paths_equal(&target, &expected_exe)
        || !shortcut_paths_equal(&work_dir, &expected_dir)
        || !shortcut_paths_equal(&icon_path, &expected_exe)
        || icon_index != 0
        || !args.trim().is_empty()
}

pub(crate) fn shortcuts_status_in(programs_dir: &Path, desktop_dir: &Path) -> ShortcutStatus {
    ShortcutStatus {
        start_menu_exists: canonical_start_menu_path(programs_dir).is_file(),
        desktop_exists: canonical_desktop_path(desktop_dir).is_file(),
    }
}

fn remove_legacy_start_menu_shortcuts(programs_dir: &Path) -> bool {
    let mut removed_any = false;
    for rel in LEGACY_START_MENU_REL_PATHS {
        let p = programs_dir.join(rel);
        if p.is_file() {
            let _ = fs::remove_file(&p);
            removed_any = true;
        }
    }
    removed_any
}

fn remove_legacy_desktop_shortcuts(desktop_dir: &Path) -> bool {
    let mut removed_any = false;
    for file in LEGACY_DESKTOP_FILES {
        let p = desktop_dir.join(file);
        if p.is_file() {
            let _ = fs::remove_file(&p);
            removed_any = true;
        }
    }
    removed_any
}

pub(crate) fn create_or_heal_all_shortcuts_in(
    programs_dir: &Path,
    desktop_dir: &Path,
    exe_path: &Path,
) -> ShortcutInstallReport {
    let start_menu_lnk = canonical_start_menu_path(programs_dir);
    let desktop_lnk = canonical_desktop_path(desktop_dir);
    let already_existed = start_menu_lnk.is_file() && desktop_lnk.is_file();

    let start_menu_ok = write_shortcut(&start_menu_lnk, exe_path);
    if start_menu_ok {
        let _ = remove_legacy_start_menu_shortcuts(programs_dir);
    }

    let desktop_ok = write_shortcut(&desktop_lnk, exe_path);
    if desktop_ok {
        let _ = remove_legacy_desktop_shortcuts(desktop_dir);
    }

    ShortcutInstallReport {
        start_menu_ok,
        desktop_ok,
        already_existed,
    }
}

pub(crate) fn heal_existing_shortcuts_in(
    programs_dir: &Path,
    desktop_dir: &Path,
    exe_path: &Path,
) -> bool {
    let mut ok = true;

    let start_menu_lnk = canonical_start_menu_path(programs_dir);
    let has_legacy_start_menu = LEGACY_START_MENU_REL_PATHS
        .iter()
        .any(|rel| programs_dir.join(rel).is_file());
    if start_menu_lnk.is_file() {
        if shortcut_needs_heal(&start_menu_lnk, exe_path) {
            ok &= write_shortcut(&start_menu_lnk, exe_path);
        }
        if has_legacy_start_menu {
            let _ = remove_legacy_start_menu_shortcuts(programs_dir);
        }
    } else if has_legacy_start_menu {
        if write_shortcut(&start_menu_lnk, exe_path) {
            let _ = remove_legacy_start_menu_shortcuts(programs_dir);
        } else {
            ok = false;
        }
    }

    let desktop_lnk = canonical_desktop_path(desktop_dir);
    let has_legacy_desktop = LEGACY_DESKTOP_FILES
        .iter()
        .any(|f| desktop_dir.join(f).is_file());
    if desktop_lnk.is_file() {
        if shortcut_needs_heal(&desktop_lnk, exe_path) {
            ok &= write_shortcut(&desktop_lnk, exe_path);
        }
        if has_legacy_desktop {
            let _ = remove_legacy_desktop_shortcuts(desktop_dir);
        }
    } else if has_legacy_desktop {
        if write_shortcut(&desktop_lnk, exe_path) {
            let _ = remove_legacy_desktop_shortcuts(desktop_dir);
        } else {
            ok = false;
        }
    }

    ok
}

pub(crate) fn remove_shortcuts_in(programs_dir: &Path, desktop_dir: &Path) -> bool {
    let mut ok = true;

    let start_menu_lnk = canonical_start_menu_path(programs_dir);
    if start_menu_lnk.is_file() && fs::remove_file(&start_menu_lnk).is_err() {
        ok = false;
    }
    for rel in LEGACY_START_MENU_REL_PATHS {
        let p = programs_dir.join(rel);
        if p.is_file() && fs::remove_file(&p).is_err() {
            ok = false;
        }
    }

    // Only removes Programs\Kerkenez if completely empty (preserves sibling suite shortcuts).
    let vendor_dir = programs_dir.join(START_MENU_VENDOR_FOLDER);
    if vendor_dir.is_dir() {
        let _ = fs::remove_dir(&vendor_dir);
    }

    let desktop_lnk = canonical_desktop_path(desktop_dir);
    if desktop_lnk.is_file() && fs::remove_file(&desktop_lnk).is_err() {
        ok = false;
    }
    for f in LEGACY_DESKTOP_FILES {
        let p = desktop_dir.join(f);
        if p.is_file() && fs::remove_file(&p).is_err() {
            ok = false;
        }
    }

    ok
}

pub fn shortcuts_status() -> ShortcutStatus {
    let user = match (resolve_start_menu_programs_dir(), resolve_desktop_dir()) {
        (Some(p), Some(d)) => shortcuts_status_in(&p, &d),
        _ => ShortcutStatus {
            start_menu_exists: false,
            desktop_exists: false,
        },
    };
    let common = match (resolve_common_programs_dir(), resolve_public_desktop_dir()) {
        (Some(p), Some(d)) => shortcuts_status_in(&p, &d),
        _ => ShortcutStatus {
            start_menu_exists: false,
            desktop_exists: false,
        },
    };
    ShortcutStatus {
        start_menu_exists: user.start_menu_exists || common.start_menu_exists,
        desktop_exists: user.desktop_exists || common.desktop_exists,
    }
}

pub fn add_start_menu_and_desktop_shortcuts() -> ShortcutInstallReport {
    let (Some(exe_path), Some(programs_dir), Some(desktop_dir)) = (
        normalized_current_exe(),
        resolve_start_menu_programs_dir(),
        resolve_desktop_dir(),
    ) else {
        return ShortcutInstallReport {
            start_menu_ok: false,
            desktop_ok: false,
            already_existed: false,
        };
    };
    create_or_heal_all_shortcuts_in(&programs_dir, &desktop_dir, &exe_path)
}

pub fn heal_existing_shortcuts() {
    let Some(exe_path) = normalized_current_exe() else {
        return;
    };
    if let (Some(programs_dir), Some(desktop_dir)) =
        (resolve_start_menu_programs_dir(), resolve_desktop_dir())
    {
        let _ = heal_existing_shortcuts_in(&programs_dir, &desktop_dir, &exe_path);
    }
    if is_process_elevated() {
        if let (Some(common_programs), Some(public_desktop)) =
            (resolve_common_programs_dir(), resolve_public_desktop_dir())
        {
            let _ = heal_existing_shortcuts_in(&common_programs, &public_desktop, &exe_path);
        }
    }
}

/// Auto-heals all registered install locations and any existing shortcuts on startup.
/// Never triggers UAC prompts and never recreates shortcuts that the user deleted.
pub fn heal_all_install_locations_on_launch() {
    ensure_kwindow_file_association();
    heal_startup_on_launch();
    let _ = ensure_uninstall_registration();
    heal_existing_shortcuts();
}

// ---------------------------------------------------------------------------
// Helper CLI Actions (invoked elevated via UAC) & Uninstall Handler
// ---------------------------------------------------------------------------

pub fn parse_helper_cli_args(args: &[OsString]) -> Option<HelperCliAction> {
    let mut install_task = false;
    let mut remove_task = false;
    let mut uninstall_machine = false;
    let mut user_sid: Option<String> = None;

    let mut i = 1usize;
    while i < args.len() {
        let s = args[i].to_string_lossy();
        if s.eq_ignore_ascii_case("--install-startup-task") {
            install_task = true;
        } else if s.eq_ignore_ascii_case("--remove-startup-task") {
            remove_task = true;
        } else if s.eq_ignore_ascii_case("--uninstall-machine-cleanup") {
            uninstall_machine = true;
        } else if s.eq_ignore_ascii_case("--user-sid") {
            if let Some(next) = args.get(i + 1) {
                let v = next.to_string_lossy().trim().to_string();
                if !v.is_empty() {
                    user_sid = Some(v);
                }
                i += 1;
            }
        }
        i += 1;
    }

    if install_task {
        Some(HelperCliAction::InstallStartupTask { user_sid })
    } else if remove_task {
        Some(HelperCliAction::RemoveStartupTask)
    } else if uninstall_machine {
        Some(HelperCliAction::UninstallMachineCleanup)
    } else {
        None
    }
}

fn perform_machine_uninstall_cleanup() -> bool {
    let _ = request_running_instance_exit();
    let mut ok = true;
    ok &= delete_startup_task_by_name(STARTUP_TASK_NAME);
    ok &= delete_reg_tree(HKEY_LOCAL_MACHINE, UNINSTALL_SUBKEY);
    if let (Some(common_programs), Some(public_desktop)) =
        (resolve_common_programs_dir(), resolve_public_desktop_dir())
    {
        ok &= remove_shortcuts_in(&common_programs, &public_desktop);
    }
    ok
}

pub fn run_helper_cli_action(action: HelperCliAction) -> i32 {
    let ok = match action {
        HelperCliAction::InstallStartupTask { user_sid } => {
            let Some(exe_path) = normalized_current_exe() else {
                return 1;
            };
            let Some(sid) = user_sid.or_else(current_user_sid_string) else {
                return 1;
            };
            let created = create_startup_task_by_name(STARTUP_TASK_NAME, &exe_path, &sid, true);
            if created {
                let _ = remove_legacy_run_entry();
                if is_machine_wide_install_path(&exe_path) {
                    let _ = ensure_uninstall_registration();
                }
            }
            created
        }
        HelperCliAction::RemoveStartupTask => delete_startup_task_by_name(STARTUP_TASK_NAME),
        HelperCliAction::UninstallMachineCleanup => perform_machine_uninstall_cleanup(),
    };
    if ok {
        0
    } else {
        1
    }
}

/// Returns `Some(is_quiet)` if `--uninstall` or `/uninstall` is present in `args`.
pub fn parse_uninstall_args(args: &[OsString]) -> Option<bool> {
    let mut uninstall = false;
    let mut quiet = false;
    for arg in args.iter().skip(1) {
        let s = arg.to_string_lossy();
        if s.eq_ignore_ascii_case("--uninstall") || s.eq_ignore_ascii_case("/uninstall") {
            uninstall = true;
        } else if s.eq_ignore_ascii_case("--quiet")
            || s.eq_ignore_ascii_case("/quiet")
            || s.eq_ignore_ascii_case("-q")
            || s.eq_ignore_ascii_case("/s")
        {
            quiet = true;
        }
    }
    if uninstall {
        Some(quiet)
    } else {
        None
    }
}

pub(crate) fn uninstall_in(
    uninstall_subkey: &str,
    run_subkey: &str,
    run_value: &str,
    programs_dir: &Path,
    desktop_dir: &Path,
    remove_assoc: bool,
) -> bool {
    let mut ok = true;
    ok &= delete_hkcu_value(run_subkey, run_value);
    ok &= remove_shortcuts_in(programs_dir, desktop_dir);
    if remove_assoc {
        ok &= remove_kwindow_file_association();
    }
    ok &= delete_reg_tree(HKEY_CURRENT_USER, uninstall_subkey);
    ok
}

fn needs_elevated_uninstall_cleanup() -> bool {
    if is_process_elevated() {
        return false;
    }
    if reg_key_exists(HKEY_LOCAL_MACHINE, UNINSTALL_SUBKEY) {
        return true;
    }
    if !matches!(
        query_startup_task_by_name(STARTUP_TASK_NAME),
        StartupTaskState::Missing
    ) {
        return true;
    }
    if let (Some(common_programs), Some(public_desktop)) =
        (resolve_common_programs_dir(), resolve_public_desktop_dir())
    {
        if any_shortcut_exists_in(&common_programs, &public_desktop) {
            return true;
        }
    }
    if let Some(ctrl) = running_instance_controller_hwnd() {
        if !is_window_accessible(ctrl) {
            return true;
        }
    }
    false
}

pub fn run_uninstall_command(quiet: bool) -> i32 {
    if !quiet {
        let title_w = to_wide_null("Uninstall Kerkenez Window");
        let msg_w = to_wide_null(
            "Remove Kerkenez Window scheduled startup task, shortcuts, .kwindow file association, and Installed Apps registration?\n\nYour settings, saved workspaces, and executable file will be kept.",
        );
        let choice = unsafe {
            MessageBoxW(
                None,
                PCWSTR(msg_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                MB_YESNO | MB_ICONQUESTION,
            )
        };
        if choice != IDYES {
            return 0;
        }
    }

    let mut machine_ok = true;
    if is_process_elevated() {
        machine_ok = perform_machine_uninstall_cleanup();
    } else if needs_elevated_uninstall_cleanup() {
        match run_self_elevated("--uninstall-machine-cleanup") {
            ElevatedRunResult::Ok => {
                machine_ok = true;
            }
            ElevatedRunResult::Cancelled => {
                if !quiet {
                    let title_w = to_wide_null("Uninstall Kerkenez Window");
                    let msg_w = to_wide_null(
                        "Uninstall cancelled: administrator approval is required to remove the elevated startup task or machine-wide registration.",
                    );
                    unsafe {
                        let _ = MessageBoxW(
                            None,
                            PCWSTR(msg_w.as_ptr()),
                            PCWSTR(title_w.as_ptr()),
                            MB_OK | MB_ICONINFORMATION,
                        );
                    }
                    return 0;
                }
                return 1;
            }
            ElevatedRunResult::Failed => {
                machine_ok = false;
            }
        }
    } else {
        let _ = request_running_instance_exit();
    }

    let user_ok = match (resolve_start_menu_programs_dir(), resolve_desktop_dir()) {
        (Some(programs_dir), Some(desktop_dir)) => uninstall_in(
            UNINSTALL_SUBKEY,
            RUN_REG_SUBKEY,
            RUN_VALUE_NAME,
            &programs_dir,
            &desktop_dir,
            true,
        ),
        _ => {
            let mut partial = delete_hkcu_value(RUN_REG_SUBKEY, RUN_VALUE_NAME);
            partial &= remove_kwindow_file_association();
            partial &= delete_reg_tree(HKEY_CURRENT_USER, UNINSTALL_SUBKEY);
            partial
        }
    };

    let ok = machine_ok && user_ok;

    if !quiet {
        let title_w = to_wide_null("Uninstall Kerkenez Window");
        let text = if ok {
            "Kerkenez Window integration, startup task, and shortcuts have been removed.\nYou can now delete KerkenezWindow.exe if desired."
        } else {
            "Some Kerkenez Window registration entries, scheduled task, or shortcuts could not be removed."
        };
        let msg_w = to_wide_null(text);
        unsafe {
            let _ = MessageBoxW(
                None,
                PCWSTR(msg_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }

    if ok {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "kerkenez_appint_{label}_{}_{nanos}",
            std::process::id()
        ))
    }

    fn unique_reg_subkey(label: &str) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!(
            r"Software\KerkenezWindow_UnitTest_{label}_{}_{nanos}",
            std::process::id()
        )
    }

    #[test]
    fn is_machine_wide_install_path_detects_program_files_and_per_user() {
        let roots = vec![
            r"C:\Program Files".to_string(),
            r"C:\Program Files (x86)".to_string(),
        ];
        assert!(is_path_under_any_root(
            Path::new(r"C:\Program Files\Kerkenez\KerkenezWindow\KerkenezWindow.exe"),
            &roots
        ));
        assert!(is_path_under_any_root(
            Path::new(r"c:\program files (x86)\KerkenezWindow\KerkenezWindow.exe"),
            &roots
        ));
        assert!(!is_path_under_any_root(
            Path::new(r"C:\Program Files Extra\KerkenezWindow.exe"),
            &roots
        ));
        assert!(!is_path_under_any_root(
            Path::new(r"C:\Users\Ismail\AppData\Local\KerkenezWindow\KerkenezWindow.exe"),
            &roots
        ));
    }

    #[test]
    fn parse_uninstall_args_handles_flags_and_quiet_modes() {
        assert_eq!(
            parse_uninstall_args(&[OsString::from("KerkenezWindow.exe")]),
            None
        );
        assert_eq!(
            parse_uninstall_args(&[
                OsString::from("KerkenezWindow.exe"),
                OsString::from("--noconfigurator"),
            ]),
            None
        );
        assert_eq!(
            parse_uninstall_args(&[
                OsString::from("KerkenezWindow.exe"),
                OsString::from("--uninstall"),
            ]),
            Some(false)
        );
        assert_eq!(
            parse_uninstall_args(&[
                OsString::from("KerkenezWindow.exe"),
                OsString::from("/UNINSTALL"),
            ]),
            Some(false)
        );
        assert_eq!(
            parse_uninstall_args(&[
                OsString::from("KerkenezWindow.exe"),
                OsString::from("--uninstall"),
                OsString::from("--quiet"),
            ]),
            Some(true)
        );
        assert_eq!(
            parse_uninstall_args(&[
                OsString::from("KerkenezWindow.exe"),
                OsString::from("/uninstall"),
                OsString::from("/S"),
            ]),
            Some(true)
        );
        assert_eq!(
            parse_uninstall_args(&[
                OsString::from("KerkenezWindow.exe"),
                OsString::from("-q"),
                OsString::from("--uninstall"),
            ]),
            Some(true)
        );
    }

    #[test]
    fn parse_helper_cli_args_handles_install_remove_and_machine_cleanup() {
        assert_eq!(
            parse_helper_cli_args(&[OsString::from("KerkenezWindow.exe")]),
            None
        );
        assert_eq!(
            parse_helper_cli_args(&[
                OsString::from("KerkenezWindow.exe"),
                OsString::from("--install-startup-task"),
                OsString::from("--user-sid"),
                OsString::from("S-1-5-21-1000"),
            ]),
            Some(HelperCliAction::InstallStartupTask {
                user_sid: Some("S-1-5-21-1000".into()),
            })
        );
        assert_eq!(
            parse_helper_cli_args(&[
                OsString::from("KerkenezWindow.exe"),
                OsString::from("--install-startup-task"),
            ]),
            Some(HelperCliAction::InstallStartupTask { user_sid: None })
        );
        assert_eq!(
            parse_helper_cli_args(&[
                OsString::from("KerkenezWindow.exe"),
                OsString::from("--remove-startup-task"),
            ]),
            Some(HelperCliAction::RemoveStartupTask)
        );
        assert_eq!(
            parse_helper_cli_args(&[
                OsString::from("KerkenezWindow.exe"),
                OsString::from("--uninstall-machine-cleanup"),
            ]),
            Some(HelperCliAction::UninstallMachineCleanup)
        );
    }

    #[test]
    fn build_and_parse_startup_task_xml_roundtrips_and_detects_drift() {
        let exe = Path::new(r"C:\Program Files\Kerkenez\R&D Window\KerkenezWindow.exe");
        let xml = build_startup_task_xml(exe, "S-1-5-21-123-456-789-1001", true);
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(xml.contains("<UserId>S-1-5-21-123-456-789-1001</UserId>"));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("R&amp;D Window"));

        let parsed = parse_startup_task_xml(&xml).expect("XML should parse");
        assert!(parsed.highest_available);
        assert_eq!(
            parsed.command,
            r"C:\Program Files\Kerkenez\R&D Window\KerkenezWindow.exe"
        );
        assert_eq!(parsed.arguments, "--noconfigurator");
        assert_eq!(parsed.working_dir, r"C:\Program Files\Kerkenez\R&D Window");
        assert!(!startup_task_needs_heal(&parsed, exe));

        // Moved exe, wrong args, or downgraded RunLevel must trigger heal.
        let moved = Path::new(r"C:\Program Files\Kerkenez\KerkenezWindow\KerkenezWindow.exe");
        assert!(startup_task_needs_heal(&parsed, moved));

        let mut downgraded = parsed.clone();
        downgraded.highest_available = false;
        assert!(startup_task_needs_heal(&downgraded, exe));

        let mut bad_args = parsed;
        bad_args.arguments = String::new();
        assert!(startup_task_needs_heal(&bad_args, exe));
    }

    #[test]
    fn schtasks_xml_schema_validates_with_real_task_scheduler() {
        let Some(user_sid) = current_user_sid_string() else {
            return;
        };
        let Some(exe) = normalized_current_exe() else {
            return;
        };
        let task_name = format!("KerkenezWindow_SchemaUnitTest_{}", std::process::id());
        let _ = delete_startup_task_by_name(&task_name);

        // Use LeastPrivilege so non-elevated test runners & CI validate the exact XML schema cleanly.
        let created = create_startup_task_by_name(&task_name, &exe, &user_sid, false);
        assert!(
            created,
            "schtasks /Create /XML failed to accept generated Task Scheduler XML"
        );

        let state = query_startup_task_by_name(&task_name);
        let cleaned = delete_startup_task_by_name(&task_name);
        assert!(cleaned, "failed to delete temporary unit test task");

        match state {
            StartupTaskState::Present(info) => {
                assert!(shortcut_paths_equal(
                    &info.command,
                    &exe.to_string_lossy()
                ));
                assert_eq!(info.arguments.trim(), STARTUP_TASK_ARGS);
                assert!(shortcut_paths_equal(
                    &info.working_dir,
                    &install_dir_string(&exe)
                ));
            }
            other => panic!("expected Present task info, got {other:?}"),
        }
    }

    #[test]
    fn uninstall_registry_register_autoheal_preserves_install_date_and_deletes() {
        let subkey = unique_reg_subkey("uninstall");
        let dir = unique_temp_dir("uninstall_reg");
        let old_dir = dir.join("old");
        let new_dir = dir.join("new");
        fs::create_dir_all(&old_dir).unwrap();
        fs::create_dir_all(&new_dir).unwrap();

        let old_exe = old_dir.join("KerkenezWindow.exe");
        let new_exe = new_dir.join("KerkenezWindow.exe");
        fs::write(&old_exe, vec![0u8; 4096]).unwrap();
        fs::write(&new_exe, vec![0u8; 8192]).unwrap();

        assert!(ensure_uninstall_registration_in_hive(
            HKEY_CURRENT_USER,
            &subkey,
            &old_exe,
            "0.2.0",
            None
        ));
        assert_eq!(
            read_reg_sz(HKEY_CURRENT_USER, &subkey, Some("DisplayName")).as_deref(),
            Some(DISPLAY_NAME)
        );
        assert_eq!(
            read_reg_sz(HKEY_CURRENT_USER, &subkey, Some("DisplayVersion")).as_deref(),
            Some("0.2.0")
        );
        assert_eq!(
            read_reg_sz(HKEY_CURRENT_USER, &subkey, Some("Publisher")).as_deref(),
            Some(PUBLISHER)
        );
        assert_eq!(
            read_reg_sz(HKEY_CURRENT_USER, &subkey, Some("InstallLocation")).as_deref(),
            Some(old_dir.to_string_lossy().as_ref())
        );
        assert_eq!(
            read_reg_sz(HKEY_CURRENT_USER, &subkey, Some("DisplayIcon")).as_deref(),
            Some(format!("{},0", old_exe.to_string_lossy()).as_str())
        );
        assert_eq!(
            read_reg_sz(HKEY_CURRENT_USER, &subkey, Some("UninstallString")).as_deref(),
            Some(format!("\"{}\" --uninstall", old_exe.to_string_lossy()).as_str())
        );
        assert_eq!(
            read_reg_sz(HKEY_CURRENT_USER, &subkey, Some("QuietUninstallString")).as_deref(),
            Some(format!("\"{}\" --uninstall --quiet", old_exe.to_string_lossy()).as_str())
        );
        assert_eq!(
            read_reg_sz(HKEY_CURRENT_USER, &subkey, Some("URLInfoAbout")).as_deref(),
            Some(URL_INFO_ABOUT)
        );
        assert_eq!(read_reg_dword(HKEY_CURRENT_USER, &subkey, "NoModify"), Some(1));
        assert_eq!(read_reg_dword(HKEY_CURRENT_USER, &subkey, "NoRepair"), Some(1));
        assert_eq!(read_reg_dword(HKEY_CURRENT_USER, &subkey, "MajorVersion"), Some(0));
        assert_eq!(read_reg_dword(HKEY_CURRENT_USER, &subkey, "MinorVersion"), Some(2));
        assert_eq!(read_reg_dword(HKEY_CURRENT_USER, &subkey, "EstimatedSize"), Some(4));

        // Seed a custom InstallDate and simulate exe move + version bump.
        assert!(write_reg_sz(HKEY_CURRENT_USER, &subkey, Some("InstallDate"), "20260115"));
        assert!(ensure_uninstall_registration_in_hive(
            HKEY_CURRENT_USER,
            &subkey,
            &new_exe,
            "1.3.4",
            None
        ));

        assert_eq!(
            read_reg_sz(HKEY_CURRENT_USER, &subkey, Some("DisplayVersion")).as_deref(),
            Some("1.3.4")
        );
        assert_eq!(
            read_reg_sz(HKEY_CURRENT_USER, &subkey, Some("InstallLocation")).as_deref(),
            Some(new_dir.to_string_lossy().as_ref())
        );
        assert_eq!(
            read_reg_sz(HKEY_CURRENT_USER, &subkey, Some("InstallDate")).as_deref(),
            Some("20260115")
        );
        assert_eq!(read_reg_dword(HKEY_CURRENT_USER, &subkey, "MajorVersion"), Some(1));
        assert_eq!(read_reg_dword(HKEY_CURRENT_USER, &subkey, "MinorVersion"), Some(3));
        assert_eq!(read_reg_dword(HKEY_CURRENT_USER, &subkey, "EstimatedSize"), Some(8));

        assert!(delete_reg_tree(HKEY_CURRENT_USER, &subkey));
        assert_eq!(read_reg_sz(HKEY_CURRENT_USER, &subkey, Some("DisplayName")), None);
        assert!(delete_reg_tree(HKEY_CURRENT_USER, &subkey));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn uninstall_registration_migration_cleans_stale_key_and_preserves_install_date() {
        let primary = unique_reg_subkey("mig_primary");
        let stale = unique_reg_subkey("mig_stale");
        let dir = unique_temp_dir("mig");
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("KerkenezWindow.exe");
        fs::write(&exe, vec![0u8; 2048]).unwrap();

        assert!(ensure_uninstall_registration_in_hive(
            HKEY_CURRENT_USER,
            &stale,
            &exe,
            "0.2.1",
            None
        ));
        assert!(write_reg_sz(HKEY_CURRENT_USER, &stale, Some("InstallDate"), "20260501"));

        assert!(ensure_uninstall_registration_with_migration(
            HKEY_CURRENT_USER,
            &primary,
            HKEY_CURRENT_USER,
            &stale,
            &exe,
            "0.2.2"
        ));

        assert!(!reg_key_exists(HKEY_CURRENT_USER, &stale));
        assert!(reg_key_exists(HKEY_CURRENT_USER, &primary));
        assert_eq!(
            read_reg_sz(HKEY_CURRENT_USER, &primary, Some("DisplayVersion")).as_deref(),
            Some("0.2.2")
        );
        assert_eq!(
            read_reg_sz(HKEY_CURRENT_USER, &primary, Some("InstallDate")).as_deref(),
            Some("20260501")
        );

        let _ = delete_reg_tree(HKEY_CURRENT_USER, &primary);
        let _ = delete_reg_tree(HKEY_CURRENT_USER, &stale);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shortcuts_create_conditional_autoheal_migration_and_uninstall_preserve_siblings() {
        let root = unique_temp_dir("shortcuts");
        let programs_dir = root.join("Programs");
        let desktop_dir = root.join("Desktop");
        let exe_v1_dir = root.join("bin_v1");
        let exe_v2_dir = root.join("bin_v2");
        let exe_v3_dir = root.join("bin_v3");
        for d in [
            &programs_dir,
            &desktop_dir,
            &exe_v1_dir,
            &exe_v2_dir,
            &exe_v3_dir,
        ] {
            fs::create_dir_all(d).unwrap();
        }

        let exe_v1 = exe_v1_dir.join("KerkenezWindow.exe");
        let exe_v2 = exe_v2_dir.join("KerkenezWindow.exe");
        let exe_v3 = exe_v3_dir.join("KerkenezWindow.exe");
        fs::write(&exe_v1, b"v1").unwrap();
        fs::write(&exe_v2, b"v2").unwrap();
        fs::write(&exe_v3, b"v3").unwrap();

        // 1. Auto-heal must NOT create shortcuts when none exist.
        assert!(heal_existing_shortcuts_in(&programs_dir, &desktop_dir, &exe_v1));
        let st0 = shortcuts_status_in(&programs_dir, &desktop_dir);
        assert!(!st0.start_menu_exists);
        assert!(!st0.desktop_exists);

        // 2. Explicit create makes both canonical shortcuts with exact metadata.
        let r1 = create_or_heal_all_shortcuts_in(&programs_dir, &desktop_dir, &exe_v1);
        assert!(r1.all_ok());
        assert!(!r1.already_existed);
        let st1 = shortcuts_status_in(&programs_dir, &desktop_dir);
        assert!(st1.both_exist());

        let sm_lnk = canonical_start_menu_path(&programs_dir);
        let dt_lnk = canonical_desktop_path(&desktop_dir);
        for lnk in [&sm_lnk, &dt_lnk] {
            let (target, wd, icon, idx, args) = read_shortcut_info(lnk).expect("read shortcut");
            assert!(
                shortcut_paths_equal(&target, &exe_v1.to_string_lossy()),
                "target mismatch: {target:?} vs {:?}",
                exe_v1
            );
            assert!(
                shortcut_paths_equal(&wd, &exe_v1_dir.to_string_lossy()),
                "wd mismatch: {wd:?} vs {:?}",
                exe_v1_dir
            );
            assert!(
                shortcut_paths_equal(&icon, &exe_v1.to_string_lossy()),
                "icon mismatch: {icon:?} vs {:?}",
                exe_v1
            );
            assert_eq!(idx, 0);
            assert!(args.trim().is_empty());
        }

        // Calling again reports already_existed = true.
        let r2 = create_or_heal_all_shortcuts_in(&programs_dir, &desktop_dir, &exe_v1);
        assert!(r2.all_ok());
        assert!(r2.already_existed);

        // 3. Moved exe heals both existing shortcuts.
        assert!(heal_existing_shortcuts_in(&programs_dir, &desktop_dir, &exe_v2));
        for lnk in [&sm_lnk, &dt_lnk] {
            let (target, wd, icon, idx, args) = read_shortcut_info(lnk).expect("read healed lnk");
            assert!(shortcut_paths_equal(&target, &exe_v2.to_string_lossy()));
            assert!(shortcut_paths_equal(&wd, &exe_v2_dir.to_string_lossy()));
            assert!(shortcut_paths_equal(&icon, &exe_v2.to_string_lossy()));
            assert_eq!(idx, 0);
            assert!(args.trim().is_empty());
        }

        // 4. Delete Desktop shortcut -> auto-heal heals Start Menu only, never recreates Desktop.
        fs::remove_file(&dt_lnk).unwrap();
        assert!(heal_existing_shortcuts_in(&programs_dir, &desktop_dir, &exe_v3));
        assert!(sm_lnk.is_file());
        assert!(!dt_lnk.is_file());
        let (target, _, _, _, _) = read_shortcut_info(&sm_lnk).expect("read sm v3");
        assert!(shortcut_paths_equal(&target, &exe_v3.to_string_lossy()));

        // 5. Legacy top-level shortcut migration + sibling preservation on uninstall.
        let legacy_sm = programs_dir.join("KerkenezWindow.lnk");
        assert!(write_shortcut(&legacy_sm, &exe_v1));
        let sibling_sm = programs_dir
            .join(START_MENU_VENDOR_FOLDER)
            .join("Kerkenez Desk.lnk");
        fs::write(&sibling_sm, b"sibling").unwrap();
        let legacy_dt = desktop_dir.join("KerkenezWindow.lnk");
        assert!(write_shortcut(&legacy_dt, &exe_v1));

        assert!(heal_existing_shortcuts_in(&programs_dir, &desktop_dir, &exe_v3));
        assert!(!legacy_sm.exists());
        assert!(!legacy_dt.exists());
        assert!(sm_lnk.is_file());
        assert!(dt_lnk.is_file());
        let (dt_target, _, _, _, _) = read_shortcut_info(&dt_lnk).expect("read migrated dt");
        assert!(shortcut_paths_equal(&dt_target, &exe_v3.to_string_lossy()));

        // Uninstall into isolated test registry subkeys preserves sibling & non-empty folder.
        let uninst_key = unique_reg_subkey("uninst_full");
        let run_key = unique_reg_subkey("run_full");
        assert!(ensure_uninstall_registration_in_hive(
            HKEY_CURRENT_USER,
            &uninst_key,
            &exe_v3,
            "0.2.2",
            None
        ));
        assert!(write_reg_sz(
            HKEY_CURRENT_USER,
            &run_key,
            Some("KerkenezWindow"),
            "test"
        ));

        assert!(uninstall_in(
            &uninst_key,
            &run_key,
            "KerkenezWindow",
            &programs_dir,
            &desktop_dir,
            false
        ));
        assert!(!sm_lnk.exists());
        assert!(!dt_lnk.exists());
        assert!(sibling_sm.is_file());
        assert!(programs_dir.join(START_MENU_VENDOR_FOLDER).is_dir());
        assert_eq!(
            read_reg_sz(HKEY_CURRENT_USER, &uninst_key, Some("DisplayName")),
            None
        );
        assert_eq!(
            read_reg_sz(HKEY_CURRENT_USER, &run_key, Some("KerkenezWindow")),
            None
        );

        // Once sibling is gone, remove_shortcuts_in removes empty Programs\Kerkenez folder.
        fs::remove_file(&sibling_sm).unwrap();
        assert!(remove_shortcuts_in(&programs_dir, &desktop_dir));
        assert!(!programs_dir.join(START_MENU_VENDOR_FOLDER).exists());

        let _ = delete_reg_tree(HKEY_CURRENT_USER, &run_key);
        let _ = fs::remove_dir_all(&root);
    }
}
