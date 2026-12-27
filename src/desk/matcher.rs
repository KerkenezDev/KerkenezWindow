use crate::desk::schema::{DeskDocument, DeskProfile, DisplayNode, PixelRect, ViewerStage};
use crate::desk::transition::PreparedTopology;
use std::collections::{HashMap, HashSet};
use windows::core::{BOOL, PCWSTR};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
    DISPLAYCONFIG_MODE_INFO_TYPE_TARGET, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_ROTATION_ROTATE180,
    DISPLAYCONFIG_ROTATION_ROTATE270, DISPLAYCONFIG_ROTATION_ROTATE90,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME,
    DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{ERROR_SUCCESS, LPARAM, LUID, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_BINARY,
    REG_VALUE_TYPE,
};

const DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_WIRED: i32 = 16;
const DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL: i32 = 17;
const MONITORINFOF_PRIMARY: u32 = 0x0000_0001;

const VIRTUAL_DRIVER_TOKENS: &[&str] = &[
    "MTTVDD",
    "VDD BY MTT",
    "VIRTUAL DISPLAY DRIVER",
    "KERKENEZCONNECT",
    "VIRTUAL",
    "INDIRECTDISPLAY",
    "PARSEC",
    "IDDSAMPLE",
    "SUPERDISPLAY",
    "SPACEDESK",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEdid {
    pub manufacturer_id: String,
    pub product_code: String,
    pub serial_number: Option<String>,
    pub numeric_serial: u32,
    pub monitor_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveDisplay {
    pub gdi_device_name: String,
    pub friendly_name: String,
    pub monitor_device_path: String,
    pub edid_fingerprint: String,
    pub pixel_rect: PixelRect,
    pub native_width: i32,
    pub native_height: i32,
    pub orientation_degrees: i32,
    pub is_primary: bool,
    pub is_virtual: bool,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
pub struct LiveDisplayEnumeration {
    pub displays: Vec<LiveDisplay>,
    pub gdi_monitor_count: usize,
    pub enumeration_incomplete: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchTier {
    EdidFingerprint,
    MonitorDevicePath,
    GdiDeviceName,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchedDisplay {
    pub node: DisplayNode,
    pub live: LiveDisplay,
    pub live_pixel_rect: PixelRect,
    pub match_tier: MatchTier,
    pub arrangement_drifted: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeskSnapshot {
    pub profile_id: String,
    pub profile_name: String,
    pub topology_fingerprint: String,
    pub viewer: ViewerStage,
    pub matched_displays: Vec<MatchedDisplay>,
    pub total_live_displays: usize,
    pub total_profile_displays: usize,
    pub exact_topology_match: bool,
    pub arrangement_drifted: bool,
    #[allow(dead_code)]
    pub topology: PreparedTopology,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DeskMatchOutcome {
    Ready(DeskSnapshot),
    UnmatchedTopology {
        active_profile_name: Option<String>,
        matched_count: usize,
        total_live_count: usize,
        total_profile_count: usize,
    },
}

// ---------------------------------------------------------------------------
// FIPS 180-4 SHA-256 (pure Rust, zero external crates)
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub fn sha256_hex_lower(input: &str) -> String {
    let data = input.as_bytes();
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64) * 8;
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

// ---------------------------------------------------------------------------
// EDID 1.3 / 1.4 Parsing & Fingerprint Parity (matches KerkenezDesk)
// ---------------------------------------------------------------------------

fn decode_pnp_letter(value: u16) -> char {
    if (1..=26).contains(&value) {
        (b'A' + (value as u8 - 1)) as char
    } else {
        'X'
    }
}

fn decode_manufacturer_id(raw: u16) -> String {
    let mut s = String::with_capacity(3);
    s.push(decode_pnp_letter((raw >> 10) & 0x1F));
    s.push(decode_pnp_letter((raw >> 5) & 0x1F));
    s.push(decode_pnp_letter(raw & 0x1F));
    s
}

fn decode_descriptor_string(data: &[u8]) -> Option<String> {
    let end = data
        .iter()
        .position(|&b| b == 0x0A || b == 0x00)
        .unwrap_or(data.len());
    let s = String::from_utf8_lossy(&data[..end]).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

pub fn parse_edid(bytes: &[u8]) -> Option<ParsedEdid> {
    const HEADER_MAGIC: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
    if bytes.len() < 128 || bytes[..8] != HEADER_MAGIC {
        return None;
    }

    let mfg_raw = u16::from_be_bytes([bytes[8], bytes[9]]);
    let manufacturer_id = decode_manufacturer_id(mfg_raw);
    let prod_raw = u16::from_le_bytes([bytes[10], bytes[11]]);
    let product_code = format!("{prod_raw:04X}");
    let numeric_serial = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);

    let mut ascii_serial: Option<String> = None;
    let mut monitor_name: Option<String> = None;
    for offset in [54usize, 72, 90, 108] {
        let block = &bytes[offset..offset + 18];
        if block[0] == 0 && block[1] == 0 && block[2] == 0 && block[4] == 0 {
            match block[3] {
                0xFF => ascii_serial = decode_descriptor_string(&block[5..18]),
                0xFC => monitor_name = decode_descriptor_string(&block[5..18]),
                _ => {}
            }
        }
    }

    let serial_number = match ascii_serial {
        Some(s) if !s.trim().is_empty() => Some(s),
        _ if numeric_serial != 0 => Some(format!("{numeric_serial:08X}")),
        _ => None,
    };

    Some(ParsedEdid {
        manufacturer_id,
        product_code,
        serial_number,
        numeric_serial,
        monitor_name,
    })
}

fn clean_serial(serial: Option<&str>) -> String {
    let Some(s) = serial else {
        return String::new();
    };
    let mut out = String::with_capacity(s.len());
    for ch in s.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch.to_ascii_uppercase());
        }
    }
    out
}

pub fn is_missing_or_zero_serial(serial: Option<&str>) -> bool {
    let clean = clean_serial(serial);
    if clean.is_empty() {
        return true;
    }
    clean
        .chars()
        .all(|c| matches!(c, '0' | 'F' | 'f' | '-' | '_'))
}

pub fn build_display_fingerprint(
    manufacturer_id: &str,
    product_code: &str,
    serial: Option<&str>,
    is_virtual: bool,
    monitor_device_path: &str,
    target_id: u32,
    native_width: i32,
    native_height: i32,
) -> String {
    let mfg = if manufacturer_id.trim().is_empty() {
        "UNK".to_string()
    } else {
        manufacturer_id.trim().to_ascii_uppercase()
    };
    let prod = if product_code.trim().is_empty() {
        "0000".to_string()
    } else {
        product_code.trim().to_ascii_uppercase()
    };
    let clean = clean_serial(serial);

    if !is_virtual && !is_missing_or_zero_serial(Some(&clean)) {
        return format!("{mfg}-{prod}-{clean}");
    }

    let serial_token = if clean.is_empty() {
        "00000000"
    } else {
        clean.as_str()
    };
    let source = format!(
        "{}|{}|{}x{}",
        monitor_device_path.trim().to_ascii_uppercase(),
        target_id,
        native_width,
        native_height
    );
    let short_hash = sha256_hex_lower(&source)[..8].to_ascii_uppercase();
    let prefix = if is_virtual { "VIRT" } else { "DEV" };
    format!("{mfg}-{prod}-{serial_token}-{prefix}{short_hash}")
}

pub fn compute_topology_fingerprint(keys: &[String]) -> String {
    if keys.is_empty() {
        return sha256_hex_lower("empty-topology");
    }
    let mut normalized: Vec<String> = keys
        .iter()
        .map(|k| k.trim().to_ascii_uppercase())
        .collect();
    normalized.sort_by(|a, b| a.cmp(b));
    sha256_hex_lower(&normalized.join("|"))
}

// ---------------------------------------------------------------------------
// Registry EDID & Live Windows Display Enumeration
// ---------------------------------------------------------------------------

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn wide_slice_to_string(slice: &[u16]) -> String {
    let end = slice.iter().position(|&u| u == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

pub fn try_read_edid_from_registry(monitor_device_path: &str) -> Option<ParsedEdid> {
    let trimmed = monitor_device_path
        .strip_prefix(r"\\?\")
        .unwrap_or(monitor_device_path);
    let parts: Vec<&str> = trimmed.split('#').collect();
    if parts.len() < 3 || !parts[0].eq_ignore_ascii_case("DISPLAY") {
        return None;
    }

    let reg_path = format!(
        r"SYSTEM\CurrentControlSet\Enum\DISPLAY\{}\{}\Device Parameters",
        parts[1], parts[2]
    );
    let sub_w = to_wide_null(&reg_path);
    let val_w = to_wide_null("EDID");

    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }

        let mut val_type = REG_VALUE_TYPE::default();
        let mut size = 0u32;
        let query_sz = RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut val_type),
            None,
            Some(&mut size),
        );
        if query_sz.is_err() || val_type != REG_BINARY || size < 128 {
            let _ = RegCloseKey(hkey);
            return None;
        }

        let mut buf = vec![0u8; size as usize];
        let query_data = RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut val_type),
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        if query_data.is_err() || (size as usize) < 128 {
            return None;
        }
        buf.truncate(size as usize);
        parse_edid(&buf)
    }
}

struct GdiMonitorEntry {
    pixel_rect: PixelRect,
    is_primary: bool,
}

unsafe extern "system" fn enum_monitor_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _lprc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let map = &mut *(lparam.0 as *mut HashMap<String, GdiMonitorEntry>);
    let mut info = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    if GetMonitorInfoW(hmon, (&mut info as *mut MONITORINFOEXW).cast()).as_bool() {
        let name = wide_slice_to_string(&info.szDevice);
        let r = info.monitorInfo.rcMonitor;
        let entry = GdiMonitorEntry {
            pixel_rect: PixelRect {
                x: r.left,
                y: r.top,
                width: r.right - r.left,
                height: r.bottom - r.top,
            },
            is_primary: (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
        };
        map.insert(name.to_ascii_uppercase(), entry);
    }
    BOOL(1)
}

fn enumerate_gdi_monitors() -> HashMap<String, GdiMonitorEntry> {
    let mut map: HashMap<String, GdiMonitorEntry> = HashMap::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor_proc),
            LPARAM((&mut map as *mut HashMap<String, GdiMonitorEntry>) as isize),
        );
    }
    map
}

fn get_source_gdi_device_name(adapter_id: LUID, source_id: u32) -> String {
    let mut info = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
    info.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
    info.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
    info.header.adapterId = adapter_id;
    info.header.id = source_id;

    let status = unsafe { DisplayConfigGetDeviceInfo(&mut info.header) };
    if status != 0 {
        return String::new();
    }
    wide_slice_to_string(&info.viewGdiDeviceName)
}

struct TargetDeviceInfo {
    friendly_name: String,
    device_path: String,
    output_tech: DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY,
    edid_mfg_id: u16,
    edid_prod_id: u16,
}

fn get_target_device_info(adapter_id: LUID, target_id: u32) -> Option<TargetDeviceInfo> {
    let mut info = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
    info.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
    info.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
    info.header.adapterId = adapter_id;
    info.header.id = target_id;

    let status = unsafe { DisplayConfigGetDeviceInfo(&mut info.header) };
    if status != 0 {
        return None;
    }
    Some(TargetDeviceInfo {
        friendly_name: wide_slice_to_string(&info.monitorFriendlyDeviceName),
        device_path: wide_slice_to_string(&info.monitorDevicePath),
        output_tech: info.outputTechnology,
        edid_mfg_id: info.edidManufactureId,
        edid_prod_id: info.edidProductCodeId,
    })
}

fn detect_is_virtual(
    output_tech: DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY,
    device_path: &str,
    friendly_name: &str,
    edid: Option<&ParsedEdid>,
) -> bool {
    if matches!(
        output_tech.0,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_WIRED
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL
    ) {
        return true;
    }
    if edid.is_some_and(|e| e.manufacturer_id.eq_ignore_ascii_case("MTT")) {
        return true;
    }
    let combined = format!(
        "{device_path} {friendly_name} {} {}",
        edid.map(|e| e.manufacturer_id.as_str()).unwrap_or(""),
        edid.and_then(|e| e.monitor_name.as_deref()).unwrap_or("")
    )
    .to_ascii_uppercase();
    VIRTUAL_DRIVER_TOKENS.iter().any(|tok| combined.contains(tok))
}

pub fn enumerate_live_displays() -> LiveDisplayEnumeration {
    let gdi_map = enumerate_gdi_monitors();
    let gdi_monitor_count = gdi_map.len();

    let mut path_count = 0u32;
    let mut mode_count = 0u32;
    let err = unsafe {
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
    };
    if err != ERROR_SUCCESS || path_count == 0 {
        return LiveDisplayEnumeration {
            displays: Vec::new(),
            gdi_monitor_count,
            enumeration_incomplete: gdi_monitor_count > 0,
        };
    }

    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
    let err = unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
    };
    if err != ERROR_SUCCESS {
        return LiveDisplayEnumeration {
            displays: Vec::new(),
            gdi_monitor_count,
            enumeration_incomplete: gdi_monitor_count > 0,
        };
    }
    paths.truncate(path_count as usize);
    modes.truncate(mode_count as usize);

    let mut displays = Vec::with_capacity(paths.len());
    let mut seen_gdi: HashSet<String> = HashSet::new();

    for path in &paths {
        let gdi_name = get_source_gdi_device_name(path.sourceInfo.adapterId, path.sourceInfo.id);
        let gdi_key = gdi_name.to_ascii_uppercase();

        // Attached-display validity guard: skip CCD paths not currently attached in GDI.
        let Some(gdi_entry) = gdi_map.get(&gdi_key) else {
            continue;
        };
        seen_gdi.insert(gdi_key);

        let target = get_target_device_info(path.targetInfo.adapterId, path.targetInfo.id);
        let (friendly_name, device_path, output_tech, ccd_mfg_id, ccd_prod_id) = match target {
            Some(t) => (
                t.friendly_name,
                t.device_path,
                t.output_tech,
                t.edid_mfg_id,
                t.edid_prod_id,
            ),
            None => (
                String::new(),
                String::new(),
                DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY(0),
                0,
                0,
            ),
        };

        let mut pixel_rect = gdi_entry.pixel_rect;
        let src_idx = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
        if let Some(mode) = modes.get(src_idx) {
            if mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
                let sm = unsafe { mode.Anonymous.sourceMode };
                if sm.width > 0 && sm.height > 0 {
                    // CCD sourceMode is always physical PerMonitorV2 pixels (matching desk.v1.json),
                    // even if queried from a DPI-unaware context such as `cargo test`.
                    pixel_rect = PixelRect {
                        x: sm.position.x,
                        y: sm.position.y,
                        width: sm.width as i32,
                        height: sm.height as i32,
                    };
                }
            }
        }

        let mut native_width = pixel_rect.width;
        let mut native_height = pixel_rect.height;
        let tgt_idx = unsafe { path.targetInfo.Anonymous.modeInfoIdx } as usize;
        if let Some(mode) = modes.get(tgt_idx) {
            if mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_TARGET {
                let tm = unsafe { mode.Anonymous.targetMode };
                let cx = tm.targetVideoSignalInfo.activeSize.cx as i32;
                let cy = tm.targetVideoSignalInfo.activeSize.cy as i32;
                if cx > 0 && cy > 0 {
                    native_width = cx;
                    native_height = cy;
                }
            }
        }

        let orientation_degrees = match path.targetInfo.rotation {
            DISPLAYCONFIG_ROTATION_ROTATE90 => 90,
            DISPLAYCONFIG_ROTATION_ROTATE180 => 180,
            DISPLAYCONFIG_ROTATION_ROTATE270 => 270,
            _ => 0,
        };

        let edid = if !device_path.is_empty() {
            try_read_edid_from_registry(&device_path)
        } else {
            None
        };
        let is_virtual = detect_is_virtual(output_tech, &device_path, &friendly_name, edid.as_ref());

        let mfg = if let Some(ref e) = edid {
            e.manufacturer_id.clone()
        } else if ccd_mfg_id != 0 {
            decode_manufacturer_id(ccd_mfg_id.swap_bytes())
        } else if is_virtual {
            "VRT".to_string()
        } else {
            "UNK".to_string()
        };
        let prod = if let Some(ref e) = edid {
            e.product_code.clone()
        } else if ccd_prod_id != 0 {
            format!("{ccd_prod_id:04X}")
        } else {
            format!("{:04X}", path.targetInfo.id & 0xFFFF)
        };
        let serial = edid.as_ref().and_then(|e| e.serial_number.as_deref());

        let edid_fingerprint = build_display_fingerprint(
            &mfg,
            &prod,
            serial,
            is_virtual,
            &device_path,
            path.targetInfo.id,
            native_width,
            native_height,
        );

        let display_friendly = if !friendly_name.trim().is_empty() {
            friendly_name
        } else if let Some(name) = edid.as_ref().and_then(|e| e.monitor_name.clone()) {
            name
        } else {
            gdi_name.clone()
        };

        displays.push(LiveDisplay {
            gdi_device_name: gdi_name,
            friendly_name: display_friendly,
            monitor_device_path: device_path,
            edid_fingerprint,
            pixel_rect,
            native_width,
            native_height,
            orientation_degrees,
            is_primary: gdi_entry.is_primary,
            is_virtual,
        });
    }

    let enumeration_incomplete = seen_gdi.len() < gdi_monitor_count;
    LiveDisplayEnumeration {
        displays,
        gdi_monitor_count,
        enumeration_incomplete,
    }
}

// ---------------------------------------------------------------------------
// Strict 3-Pass Display & Profile Topology Matching
// ---------------------------------------------------------------------------

fn match_profile_displays(profile: &DeskProfile, live_displays: &[LiveDisplay]) -> Vec<MatchedDisplay> {
    let mut used_node = vec![false; profile.displays.len()];
    let mut used_live = vec![false; live_displays.len()];
    let mut matched = Vec::new();

    // Pass 1: hardware.edidFingerprint (case-insensitive exact match)
    for (ni, node) in profile.displays.iter().enumerate() {
        let key = node.hardware.edid_fingerprint.trim();
        if key.is_empty() {
            continue;
        }
        if let Some((li, live)) = live_displays.iter().enumerate().find(|(li, l)| {
            !used_live[*li] && l.edid_fingerprint.trim().eq_ignore_ascii_case(key)
        }) {
            used_node[ni] = true;
            used_live[li] = true;
            matched.push(build_matched_display(node, live, MatchTier::EdidFingerprint));
        }
    }

    // Pass 2: hardware.monitorDevicePath (case-insensitive exact match)
    for (ni, node) in profile.displays.iter().enumerate() {
        if used_node[ni] {
            continue;
        }
        let key = node.hardware.monitor_device_path.trim();
        if key.is_empty() {
            continue;
        }
        if let Some((li, live)) = live_displays.iter().enumerate().find(|(li, l)| {
            !used_live[*li] && l.monitor_device_path.trim().eq_ignore_ascii_case(key)
        }) {
            used_node[ni] = true;
            used_live[li] = true;
            matched.push(build_matched_display(
                node,
                live,
                MatchTier::MonitorDevicePath,
            ));
        }
    }

    // Pass 3: hardware.gdiDeviceName (volatile fallback)
    for (ni, node) in profile.displays.iter().enumerate() {
        if used_node[ni] {
            continue;
        }
        let key = node.hardware.gdi_device_name.trim();
        if key.is_empty() {
            continue;
        }
        if let Some((li, live)) = live_displays.iter().enumerate().find(|(li, l)| {
            !used_live[*li] && l.gdi_device_name.trim().eq_ignore_ascii_case(key)
        }) {
            used_node[ni] = true;
            used_live[li] = true;
            matched.push(build_matched_display(node, live, MatchTier::GdiDeviceName));
        }
    }

    matched
}

fn build_matched_display(
    node: &DisplayNode,
    live: &LiveDisplay,
    match_tier: MatchTier,
) -> MatchedDisplay {
    // Live Windows pixelRect takes precedence; flag drift when OS arrangement changed.
    let live_pixel_rect = live.pixel_rect;
    let arrangement_drifted = live_pixel_rect != node.desktop.pixel_rect;
    MatchedDisplay {
        node: node.clone(),
        live: live.clone(),
        live_pixel_rect,
        match_tier,
        arrangement_drifted,
    }
}

pub fn match_document_to_displays(
    doc: &DeskDocument,
    live: &LiveDisplayEnumeration,
) -> DeskMatchOutcome {
    let total_live = live.displays.len();
    if doc.profiles.is_empty() {
        return DeskMatchOutcome::UnmatchedTopology {
            active_profile_name: None,
            matched_count: 0,
            total_live_count: total_live,
            total_profile_count: 0,
        };
    }

    let live_keys: Vec<String> = live
        .displays
        .iter()
        .map(|d| {
            if !d.edid_fingerprint.trim().is_empty() {
                d.edid_fingerprint.trim().to_ascii_uppercase()
            } else {
                format!(
                    "{}|{}x{}",
                    d.monitor_device_path, d.native_width, d.native_height
                )
                .to_ascii_uppercase()
            }
        })
        .collect();
    let live_topology_fp = compute_topology_fingerprint(&live_keys);

    // 1. Prefer exact topologyFingerprint match with >= 2 matched attached displays.
    let mut best_fp_match: Option<(&DeskProfile, Vec<MatchedDisplay>)> = None;
    for profile in &doc.profiles {
        if !profile.topology_fingerprint.trim().is_empty()
            && profile
                .topology_fingerprint
                .trim()
                .eq_ignore_ascii_case(&live_topology_fp)
        {
            let matched = match_profile_displays(profile, &live.displays);
            if matched.len() >= 2 {
                let is_better = best_fp_match
                    .as_ref()
                    .is_none_or(|(_, prev)| matched.len() > prev.len());
                if is_better {
                    best_fp_match = Some((profile, matched));
                }
            }
        }
    }
    if let Some((profile, matched)) = best_fp_match {
        return DeskMatchOutcome::Ready(build_snapshot(profile, matched, total_live, true));
    }

    // 2. Otherwise prefer any profile matching all live displays (when >= 2 live displays).
    if total_live >= 2 {
        let mut best_full: Option<(&DeskProfile, Vec<MatchedDisplay>)> = None;
        for profile in &doc.profiles {
            let matched = match_profile_displays(profile, &live.displays);
            if matched.len() == total_live {
                let is_better = best_full
                    .as_ref()
                    .is_none_or(|(p, _)| p.id != doc.active_profile_id && profile.id == doc.active_profile_id);
                if is_better {
                    best_full = Some((profile, matched));
                }
            }
        }
        if let Some((profile, matched)) = best_full {
            return DeskMatchOutcome::Ready(build_snapshot(profile, matched, total_live, true));
        }
    }

    // 3. Fallback to activeProfileId (or profiles[0]) if >= 2 attached displays match.
    let active = doc
        .profiles
        .iter()
        .find(|p| p.id == doc.active_profile_id)
        .unwrap_or(&doc.profiles[0]);
    let matched = match_profile_displays(active, &live.displays);
    if matched.len() >= 2 {
        let exact = matched.len() == total_live && matched.len() == active.displays.len();
        return DeskMatchOutcome::Ready(build_snapshot(active, matched, total_live, exact));
    }

    DeskMatchOutcome::UnmatchedTopology {
        active_profile_name: Some(active.name.clone()),
        matched_count: matched.len(),
        total_live_count: total_live,
        total_profile_count: active.displays.len(),
    }
}

fn build_snapshot(
    profile: &DeskProfile,
    matched_displays: Vec<MatchedDisplay>,
    total_live_displays: usize,
    exact_topology_match: bool,
) -> DeskSnapshot {
    let arrangement_drifted = matched_displays.iter().any(|m| m.arrangement_drifted);
    let topology = PreparedTopology::from_matched(&profile.viewer, &matched_displays);
    DeskSnapshot {
        profile_id: profile.id.clone(),
        profile_name: profile.name.clone(),
        topology_fingerprint: profile.topology_fingerprint.clone(),
        viewer: profile.viewer.clone(),
        total_profile_displays: profile.displays.len(),
        total_live_displays,
        matched_displays,
        exact_topology_match,
        arrangement_drifted,
        topology,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_edid(mfg_raw: u16, prod_le: u16, num_serial: u32, ascii_serial: Option<&str>, name: Option<&str>) -> [u8; 128] {
        let mut e = [0u8; 128];
        e[..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
        e[8..10].copy_from_slice(&mfg_raw.to_be_bytes());
        e[10..12].copy_from_slice(&prod_le.to_le_bytes());
        e[12..16].copy_from_slice(&num_serial.to_le_bytes());
        if let Some(s) = ascii_serial {
            let b = &mut e[54..72];
            b[3] = 0xFF;
            let bytes = s.as_bytes();
            let n = bytes.len().min(12);
            b[5..5 + n].copy_from_slice(&bytes[..n]);
            b[5 + n] = 0x0A;
        }
        if let Some(n_str) = name {
            let b = &mut e[72..90];
            b[3] = 0xFC;
            let bytes = n_str.as_bytes();
            let n = bytes.len().min(12);
            b[5..5 + n].copy_from_slice(&bytes[..n]);
            b[5 + n] = 0x0A;
        }
        e
    }

    #[test]
    fn sha256_and_real_fingerprints_match_kerkenez_desk_exactly() {
        // Known FIPS 180-4 test vector
        assert_eq!(
            sha256_hex_lower("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        // Exact parity with live desk.v1.json fingerprints on this machine:
        let ne160 = build_display_fingerprint(
            "BOE",
            "0D16",
            None,
            false,
            r"\\?\DISPLAY#BOE0D16#5&3736b937&0&UID4353#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}",
            4353,
            2560,
            1600,
        );
        assert_eq!(ne160, "BOE-0D16-00000000-DEVFF17FCBF");

        let arzopa = build_display_fingerprint(
            "GWD",
            "2160",
            Some("72630209"),
            false,
            r"\\?\DISPLAY#GWD2160#5&3736b937&0&UID4354#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}",
            4354,
            2560,
            1600,
        );
        assert_eq!(arzopa, "GWD-2160-72630209");

        let tabs8 = build_display_fingerprint(
            "MTT",
            "1337",
            Some("1EE71EE7"),
            true,
            r"\\?\DISPLAY#MTT1337#1&28a6823a&2&UID256#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}",
            256,
            2560,
            1600,
        );
        assert_eq!(tabs8, "MTT-1337-1EE71EE7-VIRT4F16E63B");

        let topo = compute_topology_fingerprint(&[ne160, arzopa, tabs8]);
        assert_eq!(
            topo,
            "19bffad62fea389f18028cfbf5c5895b2749d037f30153898579e5fb2326f285"
        );
    }

    #[test]
    fn edid_parser_handles_ascii_numeric_and_missing_serials() {
        // 'B' = 2, 'O' = 15, 'E' = 5 -> (2 << 10) | (15 << 5) | 5
        let boe_mfg = (2u16 << 10) | (15u16 << 5) | 5u16;
        let raw_ascii = synthetic_edid(boe_mfg, 0x0D16, 0x1122_3344, Some("ABC-123"), Some("NE160QDM"));
        let parsed = parse_edid(&raw_ascii).expect("valid edid");
        assert_eq!(parsed.manufacturer_id, "BOE");
        assert_eq!(parsed.product_code, "0D16");
        assert_eq!(parsed.serial_number.as_deref(), Some("ABC-123"));
        assert_eq!(parsed.monitor_name.as_deref(), Some("NE160QDM"));

        let raw_numeric = synthetic_edid(boe_mfg, 0x2160, 0x7263_0209, None, None);
        let parsed_num = parse_edid(&raw_numeric).expect("valid edid");
        assert_eq!(parsed_num.serial_number.as_deref(), Some("72630209"));

        let raw_zero = synthetic_edid(boe_mfg, 0x0D16, 0, None, None);
        let parsed_zero = parse_edid(&raw_zero).expect("valid edid");
        assert_eq!(parsed_zero.serial_number, None);

        assert!(is_missing_or_zero_serial(None));
        assert!(is_missing_or_zero_serial(Some("00000000")));
        assert!(is_missing_or_zero_serial(Some("FFFF-FFFF")));
        assert!(!is_missing_or_zero_serial(Some("72630209")));
    }

    #[test]
    fn strict_matching_precedence_and_duplicate_virtual_displays() {
        let doc_json = r#"{
            "schemaVersion": 1,
            "coordinateSystem": {"units":"mm","handedness":"right","upAxis":"+Y","forwardAxis":"-Z"},
            "activeProfileId": "p1",
            "profiles": [{
                "id": "p1",
                "name": "Precedence Test",
                "displays": [
                    {
                        "id": "a",
                        "displayName": "A",
                        "hardware": {
                            "edidFingerprint": "EDID-A",
                            "monitorDevicePath": "PATH-A",
                            "gdiDeviceName": "\\\\.\\DISPLAY1",
                            "isVirtual": false
                        },
                        "desktop": {"pixelRect": {"x": 0, "y": 0, "width": 2560, "height": 1600}},
                        "physical": {"activeWidthMm": 344.0, "activeHeightMm": 215.0},
                        "pose": {"centerPositionMm": {"x":0,"y":0,"z":0}, "rotationQuat": [0,0,0,1]}
                    },
                    {
                        "id": "b",
                        "displayName": "B",
                        "hardware": {
                            "edidFingerprint": "EDID-B",
                            "monitorDevicePath": "PATH-B",
                            "gdiDeviceName": "\\\\.\\DISPLAY2",
                            "isVirtual": true
                        },
                        "desktop": {"pixelRect": {"x": 2560, "y": 0, "width": 2560, "height": 1600}},
                        "physical": {"activeWidthMm": 243.4, "activeHeightMm": 137.1},
                        "pose": {"centerPositionMm": {"x":300,"y":0,"z":0}, "rotationQuat": [0,0,0,1]}
                    },
                    {
                        "id": "c",
                        "displayName": "C",
                        "hardware": {
                            "edidFingerprint": "EDID-C",
                            "monitorDevicePath": "PATH-C",
                            "gdiDeviceName": "\\\\.\\DISPLAY3",
                            "isVirtual": true
                        },
                        "desktop": {"pixelRect": {"x": 5120, "y": 0, "width": 1920, "height": 1080}},
                        "physical": {"activeWidthMm": 243.4, "activeHeightMm": 137.1},
                        "pose": {"centerPositionMm": {"x":600,"y":0,"z":0}, "rotationQuat": [0,0,0,1]}
                    }
                ]
            }]
        }"#;
        let doc: DeskDocument = serde_json::from_str(doc_json).unwrap();
        // Deliberately cross-assign GDI and devicePath so precedence is exercised:
        let live = LiveDisplayEnumeration {
            displays: vec![
                // Matches A by edidFingerprint (case-insensitive) even though path/gdi belong to B!
                LiveDisplay {
                    gdi_device_name: r"\\.\DISPLAY2".into(),
                    friendly_name: "Live1".into(),
                    monitor_device_path: "path-b".into(),
                    edid_fingerprint: "edid-a".into(),
                    pixel_rect: PixelRect { x: 0, y: 10, width: 2560, height: 1600 }, // drifted!
                    native_width: 2560,
                    native_height: 1600,
                    orientation_degrees: 0,
                    is_primary: true,
                    is_virtual: false,
                },
                // Matches B by monitorDevicePath (case-insensitive) even though gdi belongs to C!
                LiveDisplay {
                    gdi_device_name: r"\\.\DISPLAY3".into(),
                    friendly_name: "Live2".into(),
                    monitor_device_path: "path-b".into(),
                    edid_fingerprint: "UNKNOWN-B".into(),
                    pixel_rect: PixelRect { x: 2560, y: 0, width: 2560, height: 1600 },
                    native_width: 2560,
                    native_height: 1600,
                    orientation_degrees: 0,
                    is_primary: false,
                    is_virtual: true,
                },
                // Matches C by volatile gdiDeviceName fallback
                LiveDisplay {
                    gdi_device_name: r"\\.\display3".into(),
                    friendly_name: "Live3".into(),
                    monitor_device_path: "UNKNOWN-PATH".into(),
                    edid_fingerprint: "UNKNOWN-C".into(),
                    pixel_rect: PixelRect { x: 5120, y: 0, width: 1920, height: 1080 },
                    native_width: 1920,
                    native_height: 1080,
                    orientation_degrees: 0,
                    is_primary: false,
                    is_virtual: true,
                },
            ],
            gdi_monitor_count: 3,
            enumeration_incomplete: false,
        };

        let DeskMatchOutcome::Ready(snap) = match_document_to_displays(&doc, &live) else {
            panic!("expected Ready snapshot");
        };
        assert_eq!(snap.matched_displays.len(), 3);
        assert!(snap.arrangement_drifted);

        let a = snap.matched_displays.iter().find(|m| m.node.id == "a").unwrap();
        assert_eq!(a.match_tier, MatchTier::EdidFingerprint);
        assert!(a.arrangement_drifted);
        assert_eq!(a.live_pixel_rect.y, 10);

        let b = snap.matched_displays.iter().find(|m| m.node.id == "b").unwrap();
        assert_eq!(b.match_tier, MatchTier::MonitorDevicePath);
        assert!(!b.arrangement_drifted);

        let c = snap.matched_displays.iter().find(|m| m.node.id == "c").unwrap();
        assert_eq!(c.match_tier, MatchTier::GdiDeviceName);
    }

    #[test]
    fn attached_display_guard_excludes_disconnected_monitors() {
        let doc_json = r#"{
            "schemaVersion": 1,
            "coordinateSystem": {"units":"mm","handedness":"right","upAxis":"+Y","forwardAxis":"-Z"},
            "activeProfileId": "p1",
            "profiles": [{
                "id": "p1",
                "name": "3-Display",
                "displays": [
                    {
                        "id": "d1", "displayName": "D1",
                        "hardware": {"edidFingerprint":"FP1"},
                        "desktop": {"pixelRect": {"x":0,"y":0,"width":2560,"height":1600}},
                        "physical": {"activeWidthMm":344,"activeHeightMm":215},
                        "pose": {"centerPositionMm":{"x":0,"y":0,"z":0},"rotationQuat":[0,0,0,1]}
                    },
                    {
                        "id": "d2", "displayName": "D2",
                        "hardware": {"edidFingerprint":"FP2"},
                        "desktop": {"pixelRect": {"x":-2560,"y":0,"width":2560,"height":1600}},
                        "physical": {"activeWidthMm":344,"activeHeightMm":215},
                        "pose": {"centerPositionMm":{"x":-350,"y":0,"z":0},"rotationQuat":[0,0,0,1]}
                    },
                    {
                        "id": "tab", "displayName": "Tab S8",
                        "hardware": {"edidFingerprint":"FP3","isVirtual":true},
                        "desktop": {"pixelRect": {"x":-2560,"y":1600,"width":2560,"height":1600}},
                        "physical": {"activeWidthMm":243.4,"activeHeightMm":137.1},
                        "pose": {"centerPositionMm":{"x":-317,"y":-147,"z":118},"rotationQuat":[0,0,0,1]}
                    }
                ]
            }]
        }"#;
        let doc: DeskDocument = serde_json::from_str(doc_json).unwrap();
        // Only D1 and D2 attached; Tab S8 disconnected.
        let live = LiveDisplayEnumeration {
            displays: vec![
                LiveDisplay {
                    gdi_device_name: r"\\.\DISPLAY1".into(),
                    friendly_name: "D1".into(),
                    monitor_device_path: String::new(),
                    edid_fingerprint: "FP1".into(),
                    pixel_rect: PixelRect { x: 0, y: 0, width: 2560, height: 1600 },
                    native_width: 2560,
                    native_height: 1600,
                    orientation_degrees: 0,
                    is_primary: true,
                    is_virtual: false,
                },
                LiveDisplay {
                    gdi_device_name: r"\\.\DISPLAY2".into(),
                    friendly_name: "D2".into(),
                    monitor_device_path: String::new(),
                    edid_fingerprint: "FP2".into(),
                    pixel_rect: PixelRect { x: -2560, y: 0, width: 2560, height: 1600 },
                    native_width: 2560,
                    native_height: 1600,
                    orientation_degrees: 0,
                    is_primary: false,
                    is_virtual: false,
                },
            ],
            gdi_monitor_count: 2,
            enumeration_incomplete: false,
        };
        let DeskMatchOutcome::Ready(snap) = match_document_to_displays(&doc, &live) else {
            panic!("expected Ready fallback with 2 attached displays");
        };
        assert_eq!(snap.matched_displays.len(), 2);
        assert!(snap.matched_displays.iter().all(|m| m.node.id != "tab"));
    }
}
