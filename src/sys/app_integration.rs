use crate::sys::workspace_os::{
    delete_hkcu_value, ensure_kwindow_file_association, paths_roughly_equal, read_hkcu_sz,
    refresh_start_with_windows_path_if_enabled, remove_kwindow_file_association,
    request_running_instance_exit, to_wide_null, write_hkcu_sz, RUN_REG_SUBKEY, RUN_VALUE_NAME,
};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPEN_CREATE_OPTIONS,
    REG_VALUE_TYPE,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Programs, IShellLinkW, SHGetKnownFolderPath, ShellLink,
    KNOWN_FOLDER_FLAG, SLGP_RAWPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO,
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

fn read_hkcu_dword(subkey: &str, value_name: &str) -> Option<u32> {
    unsafe {
        let sub_w = to_wide_null(subkey);
        let val_w = to_wide_null(value_name);
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            KEY_READ,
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

fn write_hkcu_dword(subkey: &str, value_name: &str, data: u32) -> bool {
    unsafe {
        let sub_w = to_wide_null(subkey);
        let val_w = to_wide_null(value_name);
        let mut hkey = HKEY::default();
        let res = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_w.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPEN_CREATE_OPTIONS(0),
            KEY_WRITE,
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

fn delete_hkcu_tree(subkey: &str) -> bool {
    unsafe {
        let sub_w = to_wide_null(subkey);
        let res = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(sub_w.as_ptr()));
        res.is_ok() || res == ERROR_FILE_NOT_FOUND
    }
}

fn ensure_hkcu_sz_if_changed(subkey: &str, value_name: &str, expected: &str) -> bool {
    if read_hkcu_sz(subkey, Some(value_name)).as_deref() == Some(expected) {
        return true;
    }
    write_hkcu_sz(subkey, Some(value_name), expected)
}

fn ensure_hkcu_dword_if_changed(subkey: &str, value_name: &str, expected: u32) -> bool {
    if read_hkcu_dword(subkey, value_name) == Some(expected) {
        return true;
    }
    write_hkcu_dword(subkey, value_name, expected)
}

fn estimated_size_kb(exe_path: &Path) -> u32 {
    fs::metadata(exe_path)
        .map(|m| ((m.len().saturating_add(1023)) / 1024).max(1) as u32)
        .unwrap_or(1024)
}

pub(crate) fn ensure_uninstall_registration_in(
    subkey: &str,
    exe_path: &Path,
    version: &str,
) -> bool {
    let exe_str = exe_path.to_string_lossy().to_string();
    let install_dir = install_dir_string(exe_path);
    let display_icon = format!("{exe_str},0");
    let uninstall_str = format!("\"{exe_str}\" --uninstall");
    let quiet_uninstall_str = format!("\"{exe_str}\" --uninstall --quiet");
    let (major, minor) = parse_major_minor(version);
    let size_kb = estimated_size_kb(exe_path);

    let mut ok = true;
    ok &= ensure_hkcu_sz_if_changed(subkey, "DisplayName", DISPLAY_NAME);
    ok &= ensure_hkcu_sz_if_changed(subkey, "DisplayVersion", version);
    ok &= ensure_hkcu_sz_if_changed(subkey, "Publisher", PUBLISHER);
    ok &= ensure_hkcu_sz_if_changed(subkey, "InstallLocation", &install_dir);
    ok &= ensure_hkcu_sz_if_changed(subkey, "DisplayIcon", &display_icon);
    ok &= ensure_hkcu_sz_if_changed(subkey, "UninstallString", &uninstall_str);
    ok &= ensure_hkcu_sz_if_changed(subkey, "QuietUninstallString", &quiet_uninstall_str);
    ok &= ensure_hkcu_sz_if_changed(subkey, "URLInfoAbout", URL_INFO_ABOUT);
    ok &= ensure_hkcu_sz_if_changed(subkey, "HelpLink", HELP_LINK);

    // Preserve existing InstallDate on auto-heal; write today's date only when missing/blank.
    let has_install_date = read_hkcu_sz(subkey, Some("InstallDate"))
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if !has_install_date {
        ok &= write_hkcu_sz(subkey, Some("InstallDate"), &current_yyyymmdd());
    }

    ok &= ensure_hkcu_dword_if_changed(subkey, "NoModify", 1);
    ok &= ensure_hkcu_dword_if_changed(subkey, "NoRepair", 1);
    ok &= ensure_hkcu_dword_if_changed(subkey, "MajorVersion", major);
    ok &= ensure_hkcu_dword_if_changed(subkey, "MinorVersion", minor);
    ok &= ensure_hkcu_dword_if_changed(subkey, "EstimatedSize", size_kb);
    ok
}

pub fn ensure_uninstall_registration() -> bool {
    let Some(exe_path) = normalized_current_exe() else {
        return false;
    };
    ensure_uninstall_registration_in(UNINSTALL_SUBKEY, &exe_path, env!("CARGO_PKG_VERSION"))
}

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

fn canonical_start_menu_path(programs_dir: &Path) -> PathBuf {
    programs_dir
        .join(START_MENU_VENDOR_FOLDER)
        .join(SHORTCUT_FILENAME)
}

fn canonical_desktop_path(desktop_dir: &Path) -> PathBuf {
    desktop_dir.join(SHORTCUT_FILENAME)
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

    // Start Menu: heal canonical shortcut if present, or migrate legacy shortcut(s) to canonical path.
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

    // Desktop: heal canonical shortcut if present, or migrate legacy shortcut to canonical path.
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

    // Only removes Programs\Kerkenez if it is completely empty (preserves sibling suite shortcuts).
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
    let (Some(programs_dir), Some(desktop_dir)) =
        (resolve_start_menu_programs_dir(), resolve_desktop_dir())
    else {
        return ShortcutStatus {
            start_menu_exists: false,
            desktop_exists: false,
        };
    };
    shortcuts_status_in(&programs_dir, &desktop_dir)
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
    let (Some(exe_path), Some(programs_dir), Some(desktop_dir)) = (
        normalized_current_exe(),
        resolve_start_menu_programs_dir(),
        resolve_desktop_dir(),
    ) else {
        return;
    };
    let _ = heal_existing_shortcuts_in(&programs_dir, &desktop_dir, &exe_path);
}

/// Auto-heals all registered install locations and any existing shortcuts on startup.
/// Does not recreate shortcuts that the user deleted.
pub fn heal_all_install_locations_on_launch() {
    ensure_kwindow_file_association();
    refresh_start_with_windows_path_if_enabled();
    let _ = ensure_uninstall_registration();
    heal_existing_shortcuts();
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
    ok &= delete_hkcu_tree(uninstall_subkey);
    ok
}

pub fn run_uninstall_command(quiet: bool) -> i32 {
    if !quiet {
        let title_w = to_wide_null("Uninstall Kerkenez Window");
        let msg_w = to_wide_null(
            "Remove Kerkenez Window shortcuts, startup entry, .kwindow file association, and Installed Apps registration?\n\nYour settings, saved workspaces, and executable file will be kept.",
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

    let _ = request_running_instance_exit();

    let ok = match (resolve_start_menu_programs_dir(), resolve_desktop_dir()) {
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
            partial &= delete_hkcu_tree(UNINSTALL_SUBKEY);
            partial
        }
    };

    if !quiet {
        let title_w = to_wide_null("Uninstall Kerkenez Window");
        let text = if ok {
            "Kerkenez Window integration and shortcuts have been removed.\nYou can now delete KerkenezWindow.exe if desired."
        } else {
            "Some Kerkenez Window registration entries or shortcuts could not be removed."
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

        assert!(ensure_uninstall_registration_in(&subkey, &old_exe, "0.2.0"));
        assert_eq!(
            read_hkcu_sz(&subkey, Some("DisplayName")).as_deref(),
            Some(DISPLAY_NAME)
        );
        assert_eq!(
            read_hkcu_sz(&subkey, Some("DisplayVersion")).as_deref(),
            Some("0.2.0")
        );
        assert_eq!(
            read_hkcu_sz(&subkey, Some("Publisher")).as_deref(),
            Some(PUBLISHER)
        );
        assert_eq!(
            read_hkcu_sz(&subkey, Some("InstallLocation")).as_deref(),
            Some(old_dir.to_string_lossy().as_ref())
        );
        assert_eq!(
            read_hkcu_sz(&subkey, Some("DisplayIcon")).as_deref(),
            Some(format!("{},0", old_exe.to_string_lossy()).as_str())
        );
        assert_eq!(
            read_hkcu_sz(&subkey, Some("UninstallString")).as_deref(),
            Some(format!("\"{}\" --uninstall", old_exe.to_string_lossy()).as_str())
        );
        assert_eq!(
            read_hkcu_sz(&subkey, Some("QuietUninstallString")).as_deref(),
            Some(format!("\"{}\" --uninstall --quiet", old_exe.to_string_lossy()).as_str())
        );
        assert_eq!(
            read_hkcu_sz(&subkey, Some("URLInfoAbout")).as_deref(),
            Some(URL_INFO_ABOUT)
        );
        assert_eq!(read_hkcu_dword(&subkey, "NoModify"), Some(1));
        assert_eq!(read_hkcu_dword(&subkey, "NoRepair"), Some(1));
        assert_eq!(read_hkcu_dword(&subkey, "MajorVersion"), Some(0));
        assert_eq!(read_hkcu_dword(&subkey, "MinorVersion"), Some(2));
        assert_eq!(read_hkcu_dword(&subkey, "EstimatedSize"), Some(4));

        // Seed a custom InstallDate and simulate exe move + version bump.
        assert!(write_hkcu_sz(&subkey, Some("InstallDate"), "20260115"));
        assert!(ensure_uninstall_registration_in(&subkey, &new_exe, "1.3.4"));

        assert_eq!(
            read_hkcu_sz(&subkey, Some("DisplayVersion")).as_deref(),
            Some("1.3.4")
        );
        assert_eq!(
            read_hkcu_sz(&subkey, Some("InstallLocation")).as_deref(),
            Some(new_dir.to_string_lossy().as_ref())
        );
        assert_eq!(
            read_hkcu_sz(&subkey, Some("DisplayIcon")).as_deref(),
            Some(format!("{},0", new_exe.to_string_lossy()).as_str())
        );
        assert_eq!(
            read_hkcu_sz(&subkey, Some("UninstallString")).as_deref(),
            Some(format!("\"{}\" --uninstall", new_exe.to_string_lossy()).as_str())
        );
        assert_eq!(
            read_hkcu_sz(&subkey, Some("InstallDate")).as_deref(),
            Some("20260115")
        );
        assert_eq!(read_hkcu_dword(&subkey, "MajorVersion"), Some(1));
        assert_eq!(read_hkcu_dword(&subkey, "MinorVersion"), Some(3));
        assert_eq!(read_hkcu_dword(&subkey, "EstimatedSize"), Some(8));

        assert!(delete_hkcu_tree(&subkey));
        assert_eq!(read_hkcu_sz(&subkey, Some("DisplayName")), None);
        assert!(delete_hkcu_tree(&subkey)); // idempotent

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
            assert!(
                shortcut_paths_equal(&target, &exe_v2.to_string_lossy()),
                "healed target mismatch: {target:?} vs {:?}",
                exe_v2
            );
            assert!(
                shortcut_paths_equal(&wd, &exe_v2_dir.to_string_lossy()),
                "healed wd mismatch: {wd:?} vs {:?}",
                exe_v2_dir
            );
            assert!(
                shortcut_paths_equal(&icon, &exe_v2.to_string_lossy()),
                "healed icon mismatch: {icon:?} vs {:?}",
                exe_v2
            );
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
        let sibling_sm = programs_dir.join(START_MENU_VENDOR_FOLDER).join("Kerkenez Desk.lnk");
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
        assert!(ensure_uninstall_registration_in(&uninst_key, &exe_v3, "0.2.1"));
        assert!(write_hkcu_sz(&run_key, Some("KerkenezWindow"), "test"));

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
        assert_eq!(read_hkcu_sz(&uninst_key, Some("DisplayName")), None);
        assert_eq!(read_hkcu_sz(&run_key, Some("KerkenezWindow")), None);

        // Once sibling is gone, remove_shortcuts_in removes empty Programs\Kerkenez folder.
        fs::remove_file(&sibling_sm).unwrap();
        assert!(remove_shortcuts_in(&programs_dir, &desktop_dir));
        assert!(!programs_dir.join(START_MENU_VENDOR_FOLDER).exists());

        let _ = delete_hkcu_tree(&run_key);
        let _ = fs::remove_dir_all(&root);
    }
}
