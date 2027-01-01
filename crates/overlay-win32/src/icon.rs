//! Brand icon pixels (app / system-tray icon, Slice 3c): the same Obsidian
//! Violet tile + Leapa mark as the HUD, rendered through the Direct2D pipeline
//! into a 32-bit DIB and returned as straight-alpha RGBA8.

use std::ffi::c_void;

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, HGDIOBJ, SelectObject,
};

use crate::OverlayError;
use crate::gfx::OverlayRenderer;

/// Straight-alpha RGBA8 image (row-major, top-down).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrandIconImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Render the Leapa app/tray icon at `size`×`size` pixels (e.g. 32): `#8B5CF6`
/// rounded tile with the white arc/arrow/dot mark. Pixels outside the rounded
/// corners are transparent (alpha 0).
pub fn render_brand_icon_rgba(size: u32) -> Result<BrandIconImage, OverlayError> {
    let size = size.clamp(16, 256);
    let w = size as i32;
    let h = size as i32;
    let renderer = OverlayRenderer::new()?;
    unsafe {
        let mem_dc = CreateCompatibleDC(None);
        if mem_dc.is_invalid() {
            return Err(OverlayError::Win32("CreateCompatibleDC failed".into()));
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            bmiColors: [Default::default(); 1],
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let result = (|| -> Result<BrandIconImage, OverlayError> {
            let bitmap = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(|e| OverlayError::Win32(format!("CreateDIBSection: {e}")))?;
            let old = SelectObject(mem_dc, HGDIOBJ(bitmap.0));
            let draw = (|| -> Result<(), OverlayError> {
                renderer.begin_frame(mem_dc, w, h)?;
                let r = renderer.draw_brand_tile(size as f32);
                let end = renderer.end_frame();
                r?;
                end
            })();
            // Convert premultiplied BGRA → straight RGBA before freeing the DIB.
            let converted = if draw.is_ok() {
                let n = (size * size) as usize;
                let src = std::slice::from_raw_parts(bits as *const u8, n * 4);
                let mut rgba = vec![0u8; n * 4];
                for i in 0..n {
                    let b = src[i * 4] as u32;
                    let g = src[i * 4 + 1] as u32;
                    let r = src[i * 4 + 2] as u32;
                    let a = src[i * 4 + 3] as u32;
                    let (rr, gg, bb) = if a > 0 && a < 255 {
                        (
                            ((r * 255 + a / 2) / a).min(255),
                            ((g * 255 + a / 2) / a).min(255),
                            ((b * 255 + a / 2) / a).min(255),
                        )
                    } else {
                        (r, g, b)
                    };
                    rgba[i * 4] = rr as u8;
                    rgba[i * 4 + 1] = gg as u8;
                    rgba[i * 4 + 2] = bb as u8;
                    rgba[i * 4 + 3] = a as u8;
                }
                Ok(BrandIconImage {
                    width: size,
                    height: size,
                    rgba,
                })
            } else {
                Err(draw
                    .err()
                    .unwrap_or(OverlayError::Win32("icon draw failed".into())))
            };
            SelectObject(mem_dc, old);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            converted
        })();
        let _ = DeleteDC(mem_dc);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brand_icon_pixels_match_the_tile_and_mark() {
        let img = render_brand_icon_rgba(32).expect("render icon");
        assert_eq!((img.width, img.height), (32, 32));
        assert_eq!(img.rgba.len(), 32 * 32 * 4);
        let px = |x: usize, y: usize| -> (u8, u8, u8, u8) {
            let i = (y * 32 + x) * 4;
            (
                img.rgba[i],
                img.rgba[i + 1],
                img.rgba[i + 2],
                img.rgba[i + 3],
            )
        };
        // Rounded corner is transparent; inside the tile is brand violet, opaque.
        assert_eq!(px(0, 0).3, 0, "corner must be transparent");
        let (r, g, b, a) = px(6, 6);
        assert_eq!((r, g, b, a), (0x8B, 0x5C, 0xF6, 255), "tile violet");
        // The white mark draws bright pixels inside the tile.
        let bright = img
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0] > 200 && p[1] > 200 && p[2] > 200 && p[3] > 200)
            .count();
        assert!(bright > 25, "expected white glyph pixels, got {bright}");
        // Bottom-right region contains the mark's dot (white pixels near center-right).
        let dot_white = (10..24)
            .flat_map(|y| (10..28).map(move |x| px(x, y)))
            .filter(|(r, g, b, a)| *r > 200 && *g > 200 && *b > 200 && *a > 200)
            .count();
        assert!(dot_white > 10, "expected mark pixels, got {dot_white}");
    }
}
