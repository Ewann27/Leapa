//! Thumbnail grab for saved clips (Slice 4c): decodes the first video frame of
//! an MP4 through the Windows Media Foundation **Source Reader** and downscales
//! it to a small RGBA image. No external tools (no ffmpeg), never panics —
//! callers can fall back to a clean poster when this returns `Err`.

use windows::Win32::Media::MediaFoundation::{
    IMFMediaBuffer, IMFMediaType, IMFSample, IMFSourceReader, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION, MFCreateMediaType, MFCreateSourceReaderFromURL,
    MFMediaType_Video, MFStartup, MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::PCWSTR;

/// A decoded thumbnail: straight RGBA8, top-down rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Grab the first decodable frame of `path`, downscaled to at most `max_w`
/// pixels wide (aspect preserved). Returns a string error on any MF failure.
pub fn grab_thumbnail_rgba(path: &str, max_w: u32) -> Result<Thumbnail, String> {
    let max_w = max_w.clamp(64, 640);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let res = grab_inner(path, max_w);
        CoUninitialize();
        res
    }
}

unsafe fn grab_inner(path: &str, max_w: u32) -> Result<Thumbnail, String> {
    unsafe {
        let _ = MFStartup(MF_VERSION, 0);
        let w = wide(path);
        let reader: IMFSourceReader = MFCreateSourceReaderFromURL(PCWSTR(w.as_ptr()), None)
            .map_err(|e| format!("MFCreateSourceReaderFromURL: {e}"))?;
        let rgb: IMFMediaType = MFCreateMediaType().map_err(|e| e.to_string())?;
        rgb.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| e.to_string())?;
        rgb.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
            .map_err(|e| e.to_string())?;
        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        reader
            .SetCurrentMediaType(stream, None, &rgb)
            .map_err(|e| format!("SetCurrentMediaType(RGB32): {e}"))?;

        for _ in 0..30 {
            let mut actual_stream = 0u32;
            let mut flags = 0u32;
            let mut ts = 0i64;
            let mut sample: Option<IMFSample> = None;
            reader
                .ReadSample(
                    stream,
                    0,
                    Some(&mut actual_stream),
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                )
                .map_err(|e| format!("ReadSample: {e}"))?;
            if let Some(s) = sample {
                let buf: IMFMediaBuffer = s
                    .ConvertToContiguousBuffer()
                    .map_err(|e| format!("ConvertToContiguousBuffer: {e}"))?;
                let cur: IMFMediaType = reader
                    .GetCurrentMediaType(stream)
                    .map_err(|e| format!("GetCurrentMediaType: {e}"))?;
                let wh = cur.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                let fw = (wh >> 32) as u32;
                let fh = (wh & 0xFFFF_FFFF) as u32;
                if fw == 0 || fh == 0 {
                    return Err("decoded frame has no size".into());
                }
                let raw_stride = cur
                    .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                    .unwrap_or(fw.saturating_mul(4));
                let mut stride = raw_stride as i32;
                if stride == 0 {
                    stride = (fw * 4) as i32;
                }
                let mut ptr: *mut u8 = std::ptr::null_mut();
                let mut len: u32 = 0;
                buf.Lock(&mut ptr, None, Some(&mut len))
                    .map_err(|e| format!("Lock: {e}"))?;
                let result = {
                    let bytes = std::slice::from_raw_parts(ptr, len as usize);
                    downscale_rgb32(bytes, fw, fh, stride, max_w)
                };
                let _ = buf.Unlock();
                return result;
            }
            if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                break;
            }
        }
        Err("no video frame could be decoded".into())
    }
}

/// RGB32 (BGRX little-endian) with possibly negative stride → RGBA thumbnail.
fn downscale_rgb32(
    bytes: &[u8],
    fw: u32,
    fh: u32,
    stride: i32,
    max_w: u32,
) -> Result<Thumbnail, String> {
    let abs_stride = stride.unsigned_abs() as usize;
    let needed = abs_stride
        .checked_mul(fh as usize)
        .ok_or_else(|| "frame too large".to_string())?;
    if abs_stride < (fw as usize) * 4 || bytes.len() < needed {
        return Err(format!(
            "unexpected RGB32 buffer ({} bytes, {fw}x{fh}, stride {stride})",
            bytes.len()
        ));
    }
    let out_w = max_w.min(fw).max(1);
    let out_h = ((fh as u64 * out_w as u64 + fw as u64 / 2) / fw as u64).max(1) as u32;
    let mut rgba = vec![0u8; (out_w * out_h * 4) as usize];
    for oy in 0..out_h {
        let sy = ((oy as u64 * fh as u64) / out_h as u64) as usize;
        // Positive stride = top-down; negative = bottom-up.
        let row = if stride >= 0 {
            sy
        } else {
            fh as usize - 1 - sy
        };
        let row_off = row * abs_stride;
        for ox in 0..out_w {
            let sx = ((ox as u64 * fw as u64) / out_w as u64) as usize;
            let so = row_off + sx * 4;
            let dof = ((oy * out_w + ox) * 4) as usize;
            rgba[dof] = bytes[so + 2]; // R
            rgba[dof + 1] = bytes[so + 1]; // G
            rgba[dof + 2] = bytes[so]; // B
            rgba[dof + 3] = 255;
        }
    }
    Ok(Thumbnail {
        width: out_w,
        height: out_h,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscale_rgb32_handles_both_stride_directions() {
        // 2x2 BGRX image: top-left pure red, bottom-right pure blue.
        let mut buf = vec![0u8; 2 * 2 * 4];
        buf[0] = 0;
        buf[1] = 0;
        buf[2] = 255; // top-left R
        let last = 8 + 4;
        buf[last] = 255; // bottom-right B
        let t = downscale_rgb32(&buf, 2, 2, 8, 2).unwrap();
        assert_eq!((t.width, t.height), (2, 2));
        assert_eq!(&t.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&t.rgba[12..16], &[0, 0, 255, 255]);
        // Negative stride (bottom-up): same pixels, rows flipped.
        let mut flipped = vec![0u8; 2 * 2 * 4];
        let top = 8; // row 0 of memory becomes the bottom row
        flipped[top + 2] = 255; // red at bottom-left in image space
        let t2 = downscale_rgb32(&flipped, 2, 2, -8, 1).unwrap();
        assert_eq!((t2.width, t2.height), (1, 1));
        // 1x1 output samples source (0,0) = bottom-left = red.
        assert_eq!(&t2.rgba[0..4], &[255, 0, 0, 255]);
        assert!(downscale_rgb32(&[0u8; 4], 2, 2, 8, 2).is_err());
    }
}
