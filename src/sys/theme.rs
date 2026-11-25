use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWM_SYSTEMBACKDROP_TYPE,
    DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    REG_VALUE_TYPE,
};

#[derive(Debug, Clone, Copy)]
pub struct ThemeColors {
    pub dark_mode: bool,
    pub accent: D2D1_COLOR_F,
    pub accent_hover: D2D1_COLOR_F,
    pub accent_fill_subtle: D2D1_COLOR_F,
    pub bar_surface: D2D1_COLOR_F,
    pub bar_border: D2D1_COLOR_F,
    pub card_surface: D2D1_COLOR_F,
    pub card_border: D2D1_COLOR_F,
    pub zone_fill: D2D1_COLOR_F,
    pub zone_hover_fill: D2D1_COLOR_F,
    pub zone_border: D2D1_COLOR_F,
    pub frame_caption_bg: D2D1_COLOR_F,
    pub frame_border: D2D1_COLOR_F,
    pub text_primary: D2D1_COLOR_F,
    pub text_secondary: D2D1_COLOR_F,
    pub close_hover_bg: D2D1_COLOR_F,
    pub button_hover_bg: D2D1_COLOR_F,
    pub ghost_fill: D2D1_COLOR_F,
    pub ghost_border: D2D1_COLOR_F,
}

fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

fn read_hkcu_dword(subkey: &str, value_name: &str) -> Option<u32> {
    unsafe {
        let mut sub_w: Vec<u16> = subkey.encode_utf16().chain(Some(0)).collect();
        let mut val_w: Vec<u16> = value_name.encode_utf16().chain(Some(0)).collect();
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_w.as_mut_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
        let mut data: u32 = 0;
        let mut data_size = std::mem::size_of::<u32>() as u32;
        let mut reg_type = REG_VALUE_TYPE::default();
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_mut_ptr()),
            None,
            Some(&mut reg_type),
            Some((&mut data as *mut u32).cast()),
            Some(&mut data_size),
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

pub fn read_system_theme() -> ThemeColors {
    let dark_mode = read_hkcu_dword(
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "AppsUseLightTheme",
    )
    .map(|v| v == 0)
    .unwrap_or(true);

    // DWM AccentColor in registry is stored as 0xAABBGGRR
    let accent_abgr = read_hkcu_dword(r"Software\Microsoft\Windows\DWM", "AccentColor")
        .or_else(|| read_hkcu_dword(r"Software\Microsoft\Windows\DWM", "ColorizationColor"))
        .unwrap_or(if dark_mode { 0xFFD47800 } else { 0xFFD47800 });

    let r = (accent_abgr & 0xFF) as u8;
    let g = ((accent_abgr >> 8) & 0xFF) as u8;
    let b = ((accent_abgr >> 16) & 0xFF) as u8;

    let accent = rgba(r, g, b, 1.0);
    let accent_hover = D2D1_COLOR_F {
        r: (accent.r + 0.12).min(1.0),
        g: (accent.g + 0.12).min(1.0),
        b: (accent.b + 0.12).min(1.0),
        a: 1.0,
    };
    let accent_fill_subtle = D2D1_COLOR_F {
        a: 0.24,
        ..accent
    };

    if dark_mode {
        ThemeColors {
            dark_mode: true,
            accent,
            accent_hover,
            accent_fill_subtle,
            bar_surface: rgba(32, 32, 32, 0.72),
            bar_border: rgba(255, 255, 255, 0.12),
            card_surface: rgba(255, 255, 255, 0.05),
            card_border: rgba(255, 255, 255, 0.10),
            zone_fill: rgba(255, 255, 255, 0.09),
            zone_hover_fill: D2D1_COLOR_F { a: 0.90, ..accent },
            zone_border: rgba(255, 255, 255, 0.22),
            frame_caption_bg: rgba(32, 32, 32, 1.0),
            frame_border: rgba(255, 255, 255, 0.14),
            text_primary: rgba(255, 255, 255, 0.95),
            text_secondary: rgba(255, 255, 255, 0.65),
            close_hover_bg: rgba(196, 43, 28, 0.95),
            button_hover_bg: rgba(255, 255, 255, 0.09),
            ghost_fill: D2D1_COLOR_F { a: 0.22, ..accent },
            ghost_border: D2D1_COLOR_F { a: 0.88, ..accent },
        }
    } else {
        ThemeColors {
            dark_mode: false,
            accent,
            accent_hover,
            accent_fill_subtle,
            bar_surface: rgba(243, 243, 243, 0.78),
            bar_border: rgba(0, 0, 0, 0.10),
            card_surface: rgba(255, 255, 255, 0.45),
            card_border: rgba(0, 0, 0, 0.08),
            zone_fill: rgba(0, 0, 0, 0.07),
            zone_hover_fill: D2D1_COLOR_F { a: 0.90, ..accent },
            zone_border: rgba(0, 0, 0, 0.18),
            frame_caption_bg: rgba(243, 243, 243, 1.0),
            frame_border: rgba(0, 0, 0, 0.14),
            text_primary: rgba(20, 20, 20, 0.95),
            text_secondary: rgba(0, 0, 0, 0.60),
            close_hover_bg: rgba(196, 43, 28, 0.95),
            button_hover_bg: rgba(0, 0, 0, 0.06),
            ghost_fill: D2D1_COLOR_F { a: 0.20, ..accent },
            ghost_border: D2D1_COLOR_F { a: 0.85, ..accent },
        }
    }
}

pub fn apply_dwm_dark_mode(hwnd: HWND, dark: bool) {
    unsafe {
        let val: BOOL = BOOL::from(dark);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&val as *const BOOL).cast(),
            std::mem::size_of::<BOOL>() as u32,
        );
    }
}

pub fn apply_dwm_backdrop(hwnd: HWND, backdrop: DWM_SYSTEMBACKDROP_TYPE) {
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&backdrop as *const DWM_SYSTEMBACKDROP_TYPE).cast(),
            std::mem::size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
        );
    }
}

pub fn apply_dwm_corners(hwnd: HWND, pref: DWM_WINDOW_CORNER_PREFERENCE) {
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&pref as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
    }
}

pub fn apply_dwm_border_color(hwnd: HWND, colorref: u32) {
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&colorref as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}
