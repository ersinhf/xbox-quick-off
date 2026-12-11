use std::ffi::c_void;
use std::fs;
use std::path::Path;
use std::ptr;

use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};

const ICON_SIZE: i32 = 32;
const BASE_SIZE: usize = 100;
static CONTROLLER_BASE_BGRA: &[u8] = include_bytes!("controller_base_100.bin");

fn lerp_rgb(a: (f32, f32, f32), b: (f32, f32, f32), t: f32) -> (f32, f32, f32) {
    let t = t.clamp(0.0, 1.0);
    (
        a.0 + (b.0 - a.0) * t,
        a.1 + (b.1 - a.1) * t,
        a.2 + (b.2 - a.2) * t,
    )
}

/// Bilinearly samples premultiplied BGRA from the embedded 100x100 controller asset at normalized
/// coordinates `(u, v)` in `[0.0, 100.0)`.
fn sample_base_premul(u: f32, v: f32) -> [f32; 4] {
    let x0 = (u.floor() as i32).clamp(0, (BASE_SIZE - 1) as i32) as usize;
    let y0 = (v.floor() as i32).clamp(0, (BASE_SIZE - 1) as i32) as usize;
    let x1 = (x0 + 1).min(BASE_SIZE - 1);
    let y1 = (y0 + 1).min(BASE_SIZE - 1);
    let fx = (u - x0 as f32).clamp(0.0, 1.0);
    let fy = (v - y0 as f32).clamp(0.0, 1.0);

    let read = |sx: usize, sy: usize| -> [f32; 4] {
        let i = (sy * BASE_SIZE + sx) * 4;
        let a = CONTROLLER_BASE_BGRA[i + 3] as f32 / 255.0;
        [
            CONTROLLER_BASE_BGRA[i] as f32 * a,
            CONTROLLER_BASE_BGRA[i + 1] as f32 * a,
            CONTROLLER_BASE_BGRA[i + 2] as f32 * a,
            CONTROLLER_BASE_BGRA[i + 3] as f32,
        ]
    };

    let c00 = read(x0, y0);
    let c10 = read(x1, y0);
    let c01 = read(x0, y1);
    let c11 = read(x1, y1);

    let mut out = [0.0_f32; 4];
    for ch in 0..4 {
        let top = c00[ch] * (1.0 - fx) + c10[ch] * fx;
        let bot = c01[ch] * (1.0 - fx) + c11[ch] * fx;
        out[ch] = top * (1.0 - fy) + bot * fy;
    }
    out
}

trait SubAbs {
    fn sub_abs(self, other: f32) -> f32;
}

impl SubAbs for f32 {
    fn sub_abs(self, other: f32) -> f32 {
        (self - other).abs()
    }
}

/// Renders a `size x size` straight BGRA pixel buffer using the embedded 100x100 Xbox controller
/// image plus a razor-sharp vector-SDF green Power badge in the bottom-right corner.
pub fn render_icon_bgra_sized(size: i32, connected: bool) -> Vec<u8> {
    let mut pixels = vec![0u8; (size * size * 4) as usize];

    let scale_to_design = 32.0_f32 / (size as f32);
    let scale_to_base = (BASE_SIZE as f32) / (size as f32);
    let ss: i32 = if size <= 64 { 4 } else { 2 };
    let ss_f = ss as f32;
    let ss_total = (ss * ss) as f32;

    // Sleek bottom-right power badge in 32x32 design coordinates
    let bcx = 24.4_f32;
    let bcy = 24.4_f32;
    let badge_r = 6.3_f32;
    let badge_ring = 7.1_f32;

    for y in 0..size {
        for x in 0..size {
            // 1. Sample controller base image (box-averaged over supersamples for crisp downscaling)
            let mut base_pm = [0.0_f32; 4];
            for sy in 0..ss {
                for sx in 0..ss {
                    let u = (x as f32 + (sx as f32 + 0.5) / ss_f) * scale_to_base - 0.5;
                    let v = (y as f32 + (sy as f32 + 0.5) / ss_f) * scale_to_base - 0.5;
                    let s = sample_base_premul(u, v);
                    for ch in 0..4 {
                        base_pm[ch] += s[ch];
                    }
                }
            }
            for ch in 0..4 {
                base_pm[ch] /= ss_total;
            }

            // Gently desaturate & dim controller when disconnected
            if !connected && base_pm[3] > 0.5 {
                let lum = 0.114 * base_pm[0] + 0.587 * base_pm[1] + 0.299 * base_pm[2];
                for ch in 0..3 {
                    base_pm[ch] = (base_pm[ch] * 0.25 + lum * 0.75) * 0.78;
                }
            }

            // 2. Render anti-aliased bottom-right Power badge on top
            let mut badge_pm = [0.0_f32; 4];
            let mut ring_hits = 0.0_f32;
            for sy in 0..ss {
                for sx in 0..ss {
                    let px = (x as f32 + (sx as f32 + 0.5) / ss_f) * scale_to_design;
                    let py = (y as f32 + (sy as f32 + 0.5) / ss_f) * scale_to_design;
                    let bdx = px - bcx;
                    let bdy = py - bcy;
                    let bdist = bdx.hypot(bdy);

                    if bdist <= badge_r {
                        let t = ((py - (bcy - badge_r)) / (2.0 * badge_r)).clamp(0.0, 1.0);
                        let bg = if connected {
                            lerp_rgb((34.0, 211.0, 98.0), (16.0, 154.0, 66.0), t)
                        } else {
                            lerp_rgb((134.0, 142.0, 154.0), (96.0, 104.0, 116.0), t)
                        };

                        let ring_r = 3.2_f32;
                        let stroke = 0.80_f32;
                        let angle = bdx.atan2(-bdy).abs();
                        let on_arc = (bdist - ring_r).abs() <= stroke && angle >= 0.62;
                        let cap_x = ring_r * 0.62_f32.sin();
                        let cap_y = -ring_r * 0.62_f32.cos();
                        let on_cap = bdx.abs().sub_abs(cap_x).hypot(bdy - cap_y) <= stroke;
                        let stem_y = py.clamp(bcy - 3.85, bcy - 0.25);
                        let on_stem = (px - bcx).hypot(py - stem_y) <= stroke;

                        let col = if on_arc || on_cap || on_stem {
                            (255.0, 255.0, 255.0)
                        } else {
                            bg
                        };
                        badge_pm[0] += col.2;
                        badge_pm[1] += col.1;
                        badge_pm[2] += col.0;
                        badge_pm[3] += 255.0;
                    } else if bdist <= badge_ring {
                        ring_hits += 1.0;
                    }
                }
            }
            for ch in 0..4 {
                badge_pm[ch] /= ss_total;
            }

            // Softly carve a subtle dark separator ring only where badge overlaps controller
            if ring_hits > 0.0 && base_pm[3] > 1.0 {
                let frac = (ring_hits / ss_total).clamp(0.0, 1.0);
                let keep = 1.0 - frac * 0.72;
                base_pm[0] *= keep;
                base_pm[1] *= keep;
                base_pm[2] *= keep;
            }

            // Composite badge over controller (both premultiplied)
            let ba = (badge_pm[3] / 255.0).clamp(0.0, 1.0);
            let inv_ba = 1.0 - ba;
            let out_b = badge_pm[0] + base_pm[0] * inv_ba;
            let out_g = badge_pm[1] + base_pm[1] * inv_ba;
            let out_r = badge_pm[2] + base_pm[2] * inv_ba;
            let out_a = (badge_pm[3] + base_pm[3] * inv_ba).clamp(0.0, 255.0);

            let idx = ((y * size + x) * 4) as usize;
            if out_a > 0.5 {
                let inv_a = 255.0 / out_a;
                // Convert back to straight BGRA for Win32 HICON / ICO
                pixels[idx] = (out_b * inv_a).round().clamp(0.0, 255.0) as u8;
                pixels[idx + 1] = (out_g * inv_a).round().clamp(0.0, 255.0) as u8;
                pixels[idx + 2] = (out_r * inv_a).round().clamp(0.0, 255.0) as u8;
                pixels[idx + 3] = out_a.round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    pixels
}

/// Renders a 32x32 BGRA pixel buffer of the Xbox Controller + Corner Power Badge icon.
pub fn render_icon_bgra(connected: bool) -> Vec<u8> {
    render_icon_bgra_sized(ICON_SIZE, connected)
}

/// Procedurally creates a crisp 32x32 RGBA Xbox Controller + Corner Power Badge HICON.
pub fn create_tray_icon(connected: bool) -> Option<HICON> {
    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: ICON_SIZE,
        biHeight: -ICON_SIZE,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };

    let mut bits_ptr: *mut c_void = ptr::null_mut();
    let color_bmp: HBITMAP =
        unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0).ok()? };
    if bits_ptr.is_null() {
        unsafe {
            let _ = DeleteObject(color_bmp);
        }
        return None;
    }

    let rendered = render_icon_bgra(connected);
    let dst = unsafe {
        std::slice::from_raw_parts_mut(
            bits_ptr as *mut u8,
            (ICON_SIZE * ICON_SIZE * 4) as usize,
        )
    };
    dst.copy_from_slice(&rendered);

    let zero_mask = vec![0u8; (ICON_SIZE * ICON_SIZE / 8) as usize];
    let mask_bmp = unsafe {
        CreateBitmap(
            ICON_SIZE,
            ICON_SIZE,
            1,
            1,
            Some(zero_mask.as_ptr() as *const c_void),
        )
    };

    let info = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask_bmp,
        hbmColor: color_bmp,
    };

    let icon = unsafe { CreateIconIndirect(&info).ok() };

    unsafe {
        let _ = DeleteObject(color_bmp);
        let _ = DeleteObject(mask_bmp);
    }

    icon
}

/// Builds one 32-bit BGRA DIB + zero AND-mask payload for an ICO entry of `size x size`.
fn build_ico_dib_entry(size: u32, connected: bool) -> Vec<u8> {
    let bgra_top_down = render_icon_bgra_sized(size as i32, connected);
    let xor_size = (size * size * 4) as usize;
    let and_row_bytes = (((size + 31) / 32) * 4) as usize;
    let and_size = and_row_bytes * size as usize;

    let mut dib = Vec::with_capacity(40 + xor_size + and_size);
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&(size as i32).to_le_bytes());
    dib.extend_from_slice(&((size * 2) as i32).to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes());
    dib.extend_from_slice(&32u16.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&((xor_size + and_size) as u32).to_le_bytes());
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());

    let row_bytes = (size * 4) as usize;
    for y in (0..size as usize).rev() {
        let start = y * row_bytes;
        dib.extend_from_slice(&bgra_top_down[start..start + row_bytes]);
    }

    dib.resize(dib.len() + and_size, 0u8);
    dib
}

/// Writes a multi-resolution Windows `.ico` file (32, 48, 64, 128, 256 px) so Windows Search
/// preview panes, Start Menu, and Explorer display razor-sharp icons at every DPI.
pub fn write_ico_file(path: &Path, connected: bool) -> std::io::Result<()> {
    let sizes: [u32; 5] = [32, 48, 64, 128, 256];
    let entries: Vec<(u32, Vec<u8>)> = sizes
        .iter()
        .map(|&s| (s, build_ico_dib_entry(s, connected)))
        .collect();

    let count = entries.len() as u16;
    let header_and_dir_size = 6 + 16 * entries.len();
    let total_data: usize = entries.iter().map(|(_, d)| d.len()).sum();
    let mut out = Vec::with_capacity(header_and_dir_size + total_data);

    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());

    let mut offset = header_and_dir_size as u32;
    for (size, data) in &entries {
        let dim_byte = if *size >= 256 { 0u8 } else { *size as u8 };
        out.push(dim_byte);
        out.push(dim_byte);
        out.push(0);
        out.push(0);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }

    for (_, data) in entries {
        out.extend_from_slice(&data);
    }

    fs::write(path, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_has_bright_gamepad_and_green_badge_pixels() {
        let buf = render_icon_bgra(true);
        let mut bright_white_count = 0;
        let mut bright_green_count = 0;
        let mut transparent_count = 0;

        for px in buf.chunks_exact(4) {
            let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
            if a == 0 {
                assert_eq!((b, g, r), (0, 0, 0));
                transparent_count += 1;
            } else if a == 255 {
                if r > 200 && g > 200 && b > 200 {
                    bright_white_count += 1;
                }
                if g > 150 && r < 60 && b < 110 {
                    bright_green_count += 1;
                }
            }
        }

        assert!(bright_white_count > 100, "gamepad body pixels: {bright_white_count}");
        assert!(bright_green_count > 30, "green power badge pixels: {bright_green_count}");
        assert!(transparent_count > 150, "transparent background pixels: {transparent_count}");
    }
}
