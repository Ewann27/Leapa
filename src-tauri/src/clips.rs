//! Clip library helpers for the Tauri shell (Slice 4c): Media Foundation
//! thumbnail frames as PNG data URLs, and CF_HDROP clipboard copy so the clip
//! can be pasted into Discord / File Explorer.

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_HDROP;

/// `clip_thumbnail` command: first video frame as a PNG data URL.
#[tauri::command]
pub fn clip_thumbnail(path: String, max_w: Option<u32>) -> Result<String, String> {
    let p = std::path::Path::new(&path);
    if !p.is_file() {
        return Err("clip file not found".into());
    }
    let width = max_w.unwrap_or(320).min(480);
    let thumb = encoder_mft::grab_thumbnail_rgba(&path, width)?;
    let mut png_data = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png_data, thumb.width, thumb.height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().map_err(|e| format!("png header: {e}"))?;
        w.write_image_data(&thumb.rgba)
            .map_err(|e| format!("png data: {e}"))?;
        w.finish().map_err(|e| format!("png finish: {e}"))?;
    }
    Ok(format!("data:image/png;base64,{}", base64(&png_data)))
}

fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// DROPFILES struct (20 bytes, fWide = TRUE) followed by the UTF-16 path with
/// its double-NUL terminator — the CF_HDROP payload for one file.
pub fn build_dropfiles(path: &str) -> Vec<u8> {
    let header_len = 20u32;
    let mut wide: Vec<u16> = path.encode_utf16().collect();
    wide.push(0);
    wide.push(0);
    let mut buf = Vec::with_capacity(header_len as usize + wide.len() * 2);
    buf.extend_from_slice(&header_len.to_le_bytes()); // pFiles
    buf.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    buf.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    buf.extend_from_slice(&0u32.to_le_bytes()); // fNC
    buf.extend_from_slice(&1u32.to_le_bytes()); // fWide = TRUE
    for u in wide {
        buf.extend_from_slice(&u.to_le_bytes());
    }
    buf
}

/// `copy_clip_to_clipboard` command: puts the clip on the OS clipboard as a
/// file drop list (`CF_HDROP`), so Ctrl+V works in Discord and Explorer.
#[tauri::command]
pub fn copy_clip_to_clipboard(path: String) -> Result<(), String> {
    let p = std::path::Path::new(&path);
    if !p.is_file() {
        return Err("clip file not found".into());
    }
    let data = build_dropfiles(&path);
    unsafe {
        OpenClipboard(None).map_err(|e| format!("OpenClipboard: {e}"))?;
        let res = (|| -> Result<(), String> {
            EmptyClipboard().map_err(|e| format!("EmptyClipboard: {e}"))?;
            let hglobal =
                GlobalAlloc(GMEM_MOVEABLE, data.len()).map_err(|e| format!("GlobalAlloc: {e}"))?;
            let ptr = GlobalLock(hglobal);
            if ptr.is_null() {
                let _ = GlobalFree(Some(HGLOBAL(hglobal.0)));
                return Err("GlobalLock failed".into());
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, data.len());
            let _ = GlobalUnlock(hglobal);
            if let Err(e) = SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(hglobal.0))) {
                // Ownership only transfers on success.
                let _ = GlobalFree(Some(HGLOBAL(hglobal.0)));
                return Err(format!("SetClipboardData: {e}"));
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropfiles_layout_is_wide_single_path() {
        let buf = build_dropfiles(r"D:\clips\leapa_replay_1.mp4");
        assert_eq!(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]), 20);
        assert_eq!(u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]), 1);
        let units: Vec<u16> = (20..buf.len())
            .step_by(2)
            .map(|i| u16::from_le_bytes([buf[i], buf[i + 1]]))
            .collect();
        let text = String::from_utf16(&units[..units.len() - 2]).unwrap();
        assert_eq!(text, r"D:\clips\leapa_replay_1.mp4");
        assert!(units[units.len() - 1] == 0 && units[units.len() - 2] == 0);
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }
}
