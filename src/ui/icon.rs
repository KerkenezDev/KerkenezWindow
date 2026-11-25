use std::mem::size_of;
use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, PROPERTYKEY, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, DrawIconEx, FindWindowExW, GetClassLongPtrW,
    GetWindowThreadProcessId, SendMessageTimeoutW, DI_MASK, DI_NORMAL, GCLP_HICON, GCLP_HICONSM,
    HICON, ICONINFO, ICON_BIG, ICON_SMALL, ICON_SMALL2, SMTO_ABORTIFHUNG, WM_GETICON,
};

const ICON_SRC_SZ: usize = 64;
const CANVAS_SZ: usize = 128;

pub struct CompositeIcons {
    pub big: HICON,
    pub small: HICON,
}

pub fn destroy_hicon(icon: HICON) {
    if !icon.is_invalid() {
        unsafe {
            let _ = DestroyIcon(icon);
        }
    }
}

/// Assigns a distinct AppUserModelID per fused group so multiple groups appear as
/// separate taskbar buttons with their own dynamic composite icons.
pub fn set_window_app_user_model_id(hwnd: HWND, app_id: &str) {
    unsafe {
        let Ok(store) = SHGetPropertyStoreForWindow::<IPropertyStore>(hwnd) else {
            return;
        };
        // PKEY_AppUserModel_ID = {9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, pid 5
        let pkey = PROPERTYKEY {
            fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3),
            pid: 5,
        };
        let val = PROPVARIANT::from(app_id);
        if store.SetValue(&pkey, &val).is_ok() {
            let _ = store.Commit();
        }
    }
}

/// Builds a 2x/4x supersampled Windows 11 Fluent frosted-tile multi-app mosaic icon
/// (`64x64` big + `32x32` small) from up to 4 contained application windows.
pub fn build_group_taskbar_icons(
    panes: &[(HWND, u32)],
    template_id: &str,
    dark_mode: bool,
    accent: D2D1_COLOR_F,
) -> Option<CompositeIcons> {
    let mut extracted = Vec::with_capacity(4);
    for &(hwnd, pid) in panes.iter().take(4) {
        if let Some(buf) = load_app_icon_premul_64(hwnd, pid) {
            extracted.push(buf);
        }
    }
    if extracted.is_empty() {
        return None;
    }

    let canvas = render_mosaic_canvas(&extracted, template_id, dark_mode, accent);
    let big_buf = downsample_box(&canvas, CANVAS_SZ, 64);
    let small_buf = downsample_box(&canvas, CANVAS_SZ, 32);

    let big = bgra_premul_to_hicon(&big_buf, 64)?;
    let Some(small) = bgra_premul_to_hicon(&small_buf, 32) else {
        destroy_hicon(big);
        return None;
    };
    Some(CompositeIcons { big, small })
}

fn send_wm_geticon(hwnd: HWND, kind: u32) -> Option<HICON> {
    unsafe {
        let mut res: usize = 0;
        let ok = SendMessageTimeoutW(
            hwnd,
            WM_GETICON,
            WPARAM(kind as usize),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            25,
            Some(&mut res),
        );
        if ok.0 != 0 && res != 0 {
            let h = HICON(res as *mut _);
            if !h.is_invalid() {
                return Some(h);
            }
        }
        None
    }
}

fn find_uwp_core_window(frame_hwnd: HWND) -> Option<(HWND, u32)> {
    unsafe {
        let cls_w: Vec<u16> = "Windows.UI.Core.CoreWindow"
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let child = FindWindowExW(Some(frame_hwnd), None, PCWSTR(cls_w.as_ptr()), None).ok()?;
        if child.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(child, Some(&mut pid));
        Some((child, pid))
    }
}

fn load_exe_icon(pid: u32) -> Option<HICON> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let hproc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            hproc,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(hproc);
        if !ok || len == 0 {
            return None;
        }
        let mut sfi = SHFILEINFOW::default();
        let flags = SHGFI_ICON | SHGFI_LARGEICON;
        let ret = SHGetFileInfoW(
            PCWSTR(buf.as_ptr()),
            Default::default(),
            Some(&mut sfi),
            size_of::<SHFILEINFOW>() as u32,
            flags,
        );
        if ret != 0 && !sfi.hIcon.is_invalid() {
            Some(sfi.hIcon)
        } else {
            None
        }
    }
}

fn load_app_icon_premul_64(hwnd: HWND, pid: u32) -> Option<Vec<u8>> {
    // Borrowed handles from the window/class (never DestroyIcon these).
    let borrowed = send_wm_geticon(hwnd, ICON_BIG)
        .or_else(|| send_wm_geticon(hwnd, ICON_SMALL2))
        .or_else(|| send_wm_geticon(hwnd, ICON_SMALL))
        .or_else(|| unsafe {
            let h = GetClassLongPtrW(hwnd, GCLP_HICON) as isize;
            if h != 0 {
                Some(HICON(h as *mut _))
            } else {
                let hs = GetClassLongPtrW(hwnd, GCLP_HICONSM) as isize;
                if hs != 0 {
                    Some(HICON(hs as *mut _))
                } else {
                    None
                }
            }
        });
    if let Some(h) = borrowed {
        if let Some(px) = rasterize_hicon_premul_64(h) {
            return Some(px);
        }
    }

    if let Some((core_hwnd, core_pid)) = find_uwp_core_window(hwnd) {
        if let Some(h) = send_wm_geticon(core_hwnd, ICON_BIG)
            .or_else(|| send_wm_geticon(core_hwnd, ICON_SMALL))
        {
            if let Some(px) = rasterize_hicon_premul_64(h) {
                return Some(px);
            }
        }
        if let Some(owned) = load_exe_icon(core_pid) {
            let res = rasterize_hicon_premul_64(owned);
            destroy_hicon(owned);
            if res.is_some() {
                return res;
            }
        }
    }

    if let Some(owned) = load_exe_icon(pid) {
        let res = rasterize_hicon_premul_64(owned);
        destroy_hicon(owned);
        return res;
    }

    None
}

unsafe fn create_topdown_dib(hdc: windows::Win32::Graphics::Gdi::HDC, size: i32) -> Option<(HBITMAP, *mut u8)> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size, // top-down BGRA
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    let hbmp = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0).ok()?;
    if hbmp.is_invalid() || bits_ptr.is_null() {
        if !hbmp.is_invalid() {
            let _ = DeleteObject(hbmp.into());
        }
        return None;
    }
    Some((hbmp, bits_ptr as *mut u8))
}

fn rasterize_hicon_premul_64(hicon: HICON) -> Option<Vec<u8>> {
    unsafe {
        let screen_dc = GetDC(None);
        let hdc = CreateCompatibleDC(Some(screen_dc));
        let Some((hbmp, bits_ptr)) = create_topdown_dib(hdc, ICON_SRC_SZ as i32) else {
            let _ = DeleteDC(hdc);
            ReleaseDC(None, screen_dc);
            return None;
        };

        let byte_len = ICON_SRC_SZ * ICON_SRC_SZ * 4;
        std::ptr::write_bytes(bits_ptr, 0, byte_len);

        let old = SelectObject(hdc, HGDIOBJ(hbmp.0));
        let ok = DrawIconEx(
            hdc,
            0,
            0,
            hicon,
            ICON_SRC_SZ as i32,
            ICON_SRC_SZ as i32,
            0,
            None,
            DI_NORMAL,
        )
        .is_ok();
        let mut pixels = vec![0u8; byte_len];
        std::ptr::copy_nonoverlapping(bits_ptr, pixels.as_mut_ptr(), byte_len);
        SelectObject(hdc, old);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));

        if !ok {
            let _ = DeleteDC(hdc);
            ReleaseDC(None, screen_dc);
            return None;
        }

        let has_alpha = pixels.chunks_exact(4).any(|p| p[3] != 0);
        if !has_alpha {
            let has_rgb = pixels.chunks_exact(4).any(|p| p[0] != 0 || p[1] != 0 || p[2] != 0);
            if has_rgb {
                if let Some((mbmp, mbits)) = create_topdown_dib(hdc, ICON_SRC_SZ as i32) {
                    std::ptr::write_bytes(mbits, 0xFF, byte_len);
                    let m_old = SelectObject(hdc, HGDIOBJ(mbmp.0));
                    let m_ok = DrawIconEx(
                        hdc,
                        0,
                        0,
                        hicon,
                        ICON_SRC_SZ as i32,
                        ICON_SRC_SZ as i32,
                        0,
                        None,
                        DI_MASK,
                    )
                    .is_ok();
                    let mut mask = vec![0xFFu8; byte_len];
                    if m_ok {
                        std::ptr::copy_nonoverlapping(mbits, mask.as_mut_ptr(), byte_len);
                    }
                    SelectObject(hdc, m_old);
                    let _ = DeleteObject(HGDIOBJ(mbmp.0));

                    for (px, mp) in pixels.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
                        if mp[0] == 0 {
                            px[3] = 255;
                        } else {
                            px[0] = 0;
                            px[1] = 0;
                            px[2] = 0;
                            px[3] = 0;
                        }
                    }
                }
            } else {
                let _ = DeleteDC(hdc);
                ReleaseDC(None, screen_dc);
                return None;
            }
        }

        let _ = DeleteDC(hdc);
        ReleaseDC(None, screen_dc);
        Some(pixels)
    }
}

fn bgra_premul_to_hicon(bgra: &[u8], size: i32) -> Option<HICON> {
    unsafe {
        let screen_dc = GetDC(None);
        let hdc = CreateCompatibleDC(Some(screen_dc));
        let Some((color_bmp, bits_ptr)) = create_topdown_dib(hdc, size) else {
            let _ = DeleteDC(hdc);
            ReleaseDC(None, screen_dc);
            return None;
        };
        let len = (size as usize) * (size as usize) * 4;
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits_ptr, len.min(bgra.len()));

        let mask_bmp = CreateBitmap(size, size, 1, 1, None);
        let ii = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&ii).ok();

        let _ = DeleteObject(HGDIOBJ(color_bmp.0));
        if !mask_bmp.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(mask_bmp.0));
        }
        let _ = DeleteDC(hdc);
        ReleaseDC(None, screen_dc);
        icon
    }
}

fn rounded_box_sdf(px: f32, py: f32, cx: f32, cy: f32, half_w: f32, half_h: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (half_w - r);
    let qy = (py - cy).abs() - (half_h - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
fn blend_over_premul(dst: &mut [u8], sb: f32, sg: f32, sr: f32, sa: f32) {
    if sa <= 0.0 {
        return;
    }
    let inv_a = 1.0 - (sa / 255.0).clamp(0.0, 1.0);
    dst[0] = (sb + dst[0] as f32 * inv_a).round().clamp(0.0, 255.0) as u8;
    dst[1] = (sg + dst[1] as f32 * inv_a).round().clamp(0.0, 255.0) as u8;
    dst[2] = (sr + dst[2] as f32 * inv_a).round().clamp(0.0, 255.0) as u8;
    dst[3] = (sa + dst[3] as f32 * inv_a).round().clamp(0.0, 255.0) as u8;
}

fn draw_rounded_tile(
    canvas: &mut [u8],
    cx: f32,
    cy: f32,
    half: f32,
    radius: f32,
    fill_bgra: [u8; 4],
    border_bgra: [u8; 4],
) {
    let min_x = ((cx - half - 2.0).floor() as i32).max(0);
    let max_x = ((cx + half + 2.0).ceil() as i32).min(CANVAS_SZ as i32 - 1);
    let min_y = ((cy - half - 2.0).floor() as i32).max(0);
    let max_y = ((cy + half + 2.0).ceil() as i32).min(CANVAS_SZ as i32 - 1);

    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let d = rounded_box_sdf(x as f32 + 0.5, y as f32 + 0.5, cx, cy, half, half, radius);
            let outer_cov = (0.75 - d).clamp(0.0, 1.0);
            if outer_cov <= 0.0 {
                continue;
            }
            let inner_t = (d + 2.0).clamp(0.0, 1.0); // smooth 2px rim blend
            let fa = fill_bgra[3] as f32 / 255.0;
            let ba = border_bgra[3] as f32 / 255.0;
            let (sb, sg, sr, sa) = if inner_t > 0.0 && ba > 0.0 {
                // Blend border over fill, then scale by outer coverage
                let inv = 1.0 - ba * inner_t;
                let b = border_bgra[0] as f32 * ba * inner_t + fill_bgra[0] as f32 * fa * inv;
                let g = border_bgra[1] as f32 * ba * inner_t + fill_bgra[1] as f32 * fa * inv;
                let r = border_bgra[2] as f32 * ba * inner_t + fill_bgra[2] as f32 * fa * inv;
                let a = (ba * inner_t + fa * inv) * 255.0;
                (b * outer_cov, g * outer_cov, r * outer_cov, a * outer_cov)
            } else {
                (
                    fill_bgra[0] as f32 * fa * outer_cov,
                    fill_bgra[1] as f32 * fa * outer_cov,
                    fill_bgra[2] as f32 * fa * outer_cov,
                    fill_bgra[3] as f32 * outer_cov,
                )
            };
            let idx = ((y as usize) * CANVAS_SZ + (x as usize)) * 4;
            blend_over_premul(&mut canvas[idx..idx + 4], sb, sg, sr, sa);
        }
    }
}

fn draw_circle(canvas: &mut [u8], cx: f32, cy: f32, radius: f32, bgra: [u8; 4]) {
    let min_x = ((cx - radius - 2.0).floor() as i32).max(0);
    let max_x = ((cx + radius + 2.0).ceil() as i32).min(CANVAS_SZ as i32 - 1);
    let min_y = ((cy - radius - 2.0).floor() as i32).max(0);
    let max_y = ((cy + radius + 2.0).ceil() as i32).min(CANVAS_SZ as i32 - 1);
    let fa = bgra[3] as f32 / 255.0;

    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let dx = (x as f32 + 0.5) - cx;
            let dy = (y as f32 + 0.5) - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            let cov = (radius + 0.75 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                let idx = ((y as usize) * CANVAS_SZ + (x as usize)) * 4;
                blend_over_premul(
                    &mut canvas[idx..idx + 4],
                    bgra[0] as f32 * fa * cov,
                    bgra[1] as f32 * fa * cov,
                    bgra[2] as f32 * fa * cov,
                    bgra[3] as f32 * cov,
                );
            }
        }
    }
}

fn blit_icon_bilinear(canvas: &mut [u8], src: &[u8], dst_x: f32, dst_y: f32, dst_size: f32) {
    let x0 = (dst_x.floor() as i32).max(0);
    let y0 = (dst_y.floor() as i32).max(0);
    let x1 = ((dst_x + dst_size).ceil() as i32).min(CANVAS_SZ as i32);
    let y1 = ((dst_y + dst_size).ceil() as i32).min(CANVAS_SZ as i32);

    let max_coord = (ICON_SRC_SZ - 1) as f32;
    for y in y0..y1 {
        let v = (y as f32 + 0.5 - dst_y) * (ICON_SRC_SZ as f32) / dst_size - 0.5;
        let sy = v.clamp(0.0, max_coord);
        let iy0 = sy.floor() as usize;
        let iy1 = (iy0 + 1).min(ICON_SRC_SZ - 1);
        let fy = sy - iy0 as f32;

        for x in x0..x1 {
            let u = (x as f32 + 0.5 - dst_x) * (ICON_SRC_SZ as f32) / dst_size - 0.5;
            let sx = u.clamp(0.0, max_coord);
            let ix0 = sx.floor() as usize;
            let ix1 = (ix0 + 1).min(ICON_SRC_SZ - 1);
            let fx = sx - ix0 as f32;

            let p00 = &src[(iy0 * ICON_SRC_SZ + ix0) * 4..];
            let p10 = &src[(iy0 * ICON_SRC_SZ + ix1) * 4..];
            let p01 = &src[(iy1 * ICON_SRC_SZ + ix0) * 4..];
            let p11 = &src[(iy1 * ICON_SRC_SZ + ix1) * 4..];

            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;

            let sb = p00[0] as f32 * w00 + p10[0] as f32 * w10 + p01[0] as f32 * w01 + p11[0] as f32 * w11;
            let sg = p00[1] as f32 * w00 + p10[1] as f32 * w10 + p01[1] as f32 * w01 + p11[1] as f32 * w11;
            let sr = p00[2] as f32 * w00 + p10[2] as f32 * w10 + p01[2] as f32 * w01 + p11[2] as f32 * w11;
            let sa = p00[3] as f32 * w00 + p10[3] as f32 * w10 + p01[3] as f32 * w01 + p11[3] as f32 * w11;

            let idx = ((y as usize) * CANVAS_SZ + (x as usize)) * 4;
            blend_over_premul(&mut canvas[idx..idx + 4], sb, sg, sr, sa);
        }
    }
}

pub fn render_mosaic_canvas(
    icons: &[Vec<u8>],
    template_id: &str,
    dark_mode: bool,
    accent: D2D1_COLOR_F,
) -> Vec<u8> {
    let mut canvas = vec![0u8; CANVAS_SZ * CANVAS_SZ * 4];
    let (fill, border) = if dark_mode {
        ([38, 38, 42, 224], [255, 255, 255, 58])
    } else {
        ([246, 246, 250, 236], [0, 0, 0, 44])
    };
    draw_rounded_tile(&mut canvas, 64.0, 64.0, 60.0, 22.0, fill, border);

    let count = icons.len();
    match count {
        0 => {}
        1 => {
            blit_icon_bilinear(&mut canvas, &icons[0], 22.0, 22.0, 84.0);
            let halo = if dark_mode { [32, 32, 36, 245] } else { [248, 248, 252, 245] };
            draw_circle(&mut canvas, 98.0, 98.0, 14.0, halo);
            let ab = (accent.b * 255.0).round().clamp(0.0, 255.0) as u8;
            let ag = (accent.g * 255.0).round().clamp(0.0, 255.0) as u8;
            let ar = (accent.r * 255.0).round().clamp(0.0, 255.0) as u8;
            draw_circle(&mut canvas, 98.0, 98.0, 10.0, [ab, ag, ar, 255]);
        }
        2 => {
            blit_icon_bilinear(&mut canvas, &icons[0], 10.0, 10.0, 74.0);
            let halo = if dark_mode { [36, 36, 40, 200] } else { [244, 244, 248, 210] };
            draw_rounded_tile(&mut canvas, 81.0, 81.0, 40.0, 14.0, halo, [0, 0, 0, 0]);
            blit_icon_bilinear(&mut canvas, &icons[1], 44.0, 44.0, 74.0);
        }
        3 => {
            let slots = if template_id.contains("stack") && !template_id.contains("25_50") {
                [(8.0, 35.0, 58.0), (70.0, 12.0, 48.0), (70.0, 68.0, 48.0)]
            } else {
                [(14.0, 12.0, 48.0), (66.0, 12.0, 48.0), (40.0, 68.0, 48.0)]
            };
            for (ico, &(x, y, sz)) in icons.iter().zip(slots.iter()) {
                blit_icon_bilinear(&mut canvas, ico, x, y, sz);
            }
        }
        _ => {
            let slots = [
                (12.0, 12.0, 48.0),
                (68.0, 12.0, 48.0),
                (12.0, 68.0, 48.0),
                (68.0, 68.0, 48.0),
            ];
            for (ico, &(x, y, sz)) in icons.iter().zip(slots.iter()) {
                blit_icon_bilinear(&mut canvas, ico, x, y, sz);
            }
        }
    }

    canvas
}

pub fn downsample_box(src: &[u8], src_sz: usize, dst_sz: usize) -> Vec<u8> {
    let factor = (src_sz / dst_sz).max(1);
    let area = (factor * factor) as u32;
    let mut out = vec![0u8; dst_sz * dst_sz * 4];
    for dy in 0..dst_sz {
        for dx in 0..dst_sz {
            let mut sb = 0u32;
            let mut sg = 0u32;
            let mut sr = 0u32;
            let mut sa = 0u32;
            for oy in 0..factor {
                let sy = dy * factor + oy;
                for ox in 0..factor {
                    let sx = dx * factor + ox;
                    let idx = (sy * src_sz + sx) * 4;
                    sb += src[idx] as u32;
                    sg += src[idx + 1] as u32;
                    sr += src[idx + 2] as u32;
                    sa += src[idx + 3] as u32;
                }
            }
            let didx = (dy * dst_sz + dx) * 4;
            out[didx] = (sb / area) as u8;
            out[didx + 1] = (sg / area) as u8;
            out[didx + 2] = (sr / area) as u8;
            out[didx + 3] = (sa / area) as u8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_icon(b: u8, g: u8, r: u8) -> Vec<u8> {
        let mut buf = vec![0u8; ICON_SRC_SZ * ICON_SRC_SZ * 4];
        for y in 8..ICON_SRC_SZ - 8 {
            for x in 8..ICON_SRC_SZ - 8 {
                let idx = (y * ICON_SRC_SZ + x) * 4;
                buf[idx] = b;
                buf[idx + 1] = g;
                buf[idx + 2] = r;
                buf[idx + 3] = 255;
            }
        }
        buf
    }

    #[test]
    fn composite_icon_builder_handles_1_to_4_synthetic_icons() {
        let accent = D2D1_COLOR_F {
            r: 0.0,
            g: 0.47,
            b: 0.83,
            a: 1.0,
        };
        let pool = [
            synthetic_icon(240, 120, 30),
            synthetic_icon(40, 200, 80),
            synthetic_icon(60, 80, 230),
            synthetic_icon(220, 200, 40),
        ];

        for (n, tmpl) in [
            (1, "std_50_50"),
            (2, "std_66_34"),
            (3, "std_66_stack"),
            (3, "std_3col"),
            (4, "std_2x2"),
        ] {
            let canvas = render_mosaic_canvas(&pool[..n], tmpl, true, accent);
            let big = downsample_box(&canvas, CANVAS_SZ, 64);
            let small = downsample_box(&canvas, CANVAS_SZ, 32);
            assert_eq!(big.len(), 64 * 64 * 4);
            assert_eq!(small.len(), 32 * 32 * 4);
            assert!(big.chunks_exact(4).any(|p| p[3] > 200), "n={n} tmpl={tmpl}");
            assert!(small.chunks_exact(4).any(|p| p[3] > 200), "n={n} tmpl={tmpl}");
        }
    }
}
