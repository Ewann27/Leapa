//! Thumbnail grab for saved clips (Slice 4c, hotfix): decodes the first video
//! frame of an MP4 through the Windows Media Foundation **Source Reader** and
//! downscales it to a small RGBA image. No external tools (no ffmpeg).
//!
//! Hotfix note: the H.264 decoder MFT on Windows 10 **rejects RGB32 output**
//! (`SetCurrentMediaType(RGB32)` → `MF_E_INVALIDMEDIATYPE` 0xC00D36B4), which
//! previously made every Library thumbnail fail silently. We now ask for the
//! decoder's native **NV12** output first and convert it ourselves (BT.709
//! limited range), falling back to RGB32 only if NV12 is refused, and retry
//! once on transient failures. Errors are returned with the exact HRESULT and
//! also logged to stderr — never swallowed.

use windows::Win32::Media::MediaFoundation::{
    IMFMediaBuffer, IMFMediaType, IMFSample, IMFSourceReader, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION, MFCreateMediaType, MFCreateSourceReaderFromURL,
    MFMediaType_Video, MFStartup, MFVideoFormat_NV12, MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::{GUID, PCWSTR};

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

#[derive(Clone, Copy)]
enum Pixels {
    Nv12,
    Rgb32,
}

/// Grab the first decodable frame of `path`, downscaled to at most `max_w`
/// pixels wide (aspect preserved). Retries once on transient MF failures and
/// returns the exact HRESULT text when every attempt fails.
pub fn grab_thumbnail_rgba(path: &str, max_w: u32) -> Result<Thumbnail, String> {
    let max_w = max_w.clamp(64, 640);
    let mut last_err = String::new();
    for attempt in 0..2 {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let res = grab_once(path, max_w);
            CoUninitialize();
            match res {
                Ok(t) => return Ok(t),
                Err(e) => {
                    eprintln!("thumbnail: attempt {} for {path} failed: {e}", attempt + 1);
                    last_err = e;
                }
            }
        }
    }
    Err(last_err)
}

fn grab_once(path: &str, max_w: u32) -> Result<Thumbnail, String> {
    // NV12 is the H.264 decoder's native output and is accepted on Win10/11.
    match grab_with(path, max_w, Pixels::Nv12) {
        Ok(t) => Ok(t),
        Err(nv12_err) => match grab_with(path, max_w, Pixels::Rgb32) {
            Ok(t) => Ok(t),
            Err(rgb_err) => Err(format!(
                "NV12 failed ({nv12_err}); RGB32 failed ({rgb_err})"
            )),
        },
    }
}

fn grab_with(path: &str, max_w: u32, pixels: Pixels) -> Result<Thumbnail, String> {
    unsafe {
        let _ = MFStartup(MF_VERSION, 0);
        let w = wide(path);
        let reader: IMFSourceReader = MFCreateSourceReaderFromURL(PCWSTR(w.as_ptr()), None)
            .map_err(|e| format!("MFCreateSourceReaderFromURL: {e}"))?;
        let want: IMFMediaType = MFCreateMediaType().map_err(|e| e.to_string())?;
        let subtype: GUID = match pixels {
            Pixels::Nv12 => MFVideoFormat_NV12,
            Pixels::Rgb32 => MFVideoFormat_RGB32,
        };
        want.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| e.to_string())?;
        want.SetGUID(&MF_MT_SUBTYPE, &subtype)
            .map_err(|e| e.to_string())?;
        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        reader
            .SetCurrentMediaType(stream, None, &want)
            .map_err(|e| format!("SetCurrentMediaType({}): {e}", pixels_label(pixels)))?;

        for _ in 0..60 {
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
                let default_stride = match pixels {
                    Pixels::Nv12 => fw,
                    Pixels::Rgb32 => fw.saturating_mul(4),
                };
                let raw_stride = cur
                    .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                    .unwrap_or(default_stride);
                let mut stride = raw_stride as i32;
                if stride == 0 {
                    stride = default_stride as i32;
                }
                let mut ptr: *mut u8 = std::ptr::null_mut();
                let mut len: u32 = 0;
                buf.Lock(&mut ptr, None, Some(&mut len))
                    .map_err(|e| format!("Lock: {e}"))?;
                let result = {
                    let bytes = std::slice::from_raw_parts(ptr, len as usize);
                    match pixels {
                        Pixels::Nv12 => downscale_nv12(bytes, fw, fh, stride, max_w),
                        Pixels::Rgb32 => downscale_rgb32(bytes, fw, fh, stride, max_w),
                    }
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

fn pixels_label(p: Pixels) -> &'static str {
    match p {
        Pixels::Nv12 => "NV12",
        Pixels::Rgb32 => "RGB32",
    }
}

/// NV12 (Y plane + interleaved UV plane, possibly negative stride) → RGBA
/// thumbnail with nearest-neighbour sampling. BT.709 limited range.
fn downscale_nv12(
    bytes: &[u8],
    fw: u32,
    fh: u32,
    stride: i32,
    max_w: u32,
) -> Result<Thumbnail, String> {
    let abs_stride = stride.unsigned_abs() as usize;
    if abs_stride < fw as usize {
        return Err(format!("unexpected NV12 stride {stride} for width {fw}"));
    }
    let chroma_h = fh.div_ceil(2) as usize;
    let y_len = abs_stride
        .checked_mul(fh as usize)
        .ok_or_else(|| "frame too large".to_string())?;
    let needed = y_len + abs_stride * chroma_h;
    if bytes.len() < needed {
        return Err(format!(
            "unexpected NV12 buffer ({} bytes, need {needed} for {fw}x{fh} stride {stride})",
            bytes.len()
        ));
    }
    let out_w = max_w.min(fw).max(1);
    let out_h = ((fh as u64 * out_w as u64 + fw as u64 / 2) / fw as u64).max(1) as u32;
    let mut rgba = vec![0u8; (out_w * out_h * 4) as usize];
    let fh_us = fh as usize;
    for oy in 0..out_h {
        let sy = ((oy as u64 * fh as u64) / out_h as u64) as usize;
        let y_row = if stride >= 0 { sy } else { fh_us - 1 - sy };
        let cy = (sy / 2).min(chroma_h - 1);
        let uv_row = if stride >= 0 { cy } else { chroma_h - 1 - cy };
        for ox in 0..out_w {
            let sx = ((ox as u64 * fw as u64) / out_w as u64) as usize;
            let y = bytes[y_row * abs_stride + sx] as i32;
            let uv_off = y_len + uv_row * abs_stride + (sx / 2) * 2;
            let u = bytes[uv_off] as i32 - 128;
            let v = bytes[uv_off + 1] as i32 - 128;
            let c = 298 * (y - 16);
            let r = clamp_u8((c + 459 * v + 128) >> 8);
            let g = clamp_u8((c - 55 * u - 136 * v + 128) >> 8);
            let b = clamp_u8((c + 541 * u + 128) >> 8);
            let dof = ((oy * out_w + ox) * 4) as usize;
            rgba[dof] = r;
            rgba[dof + 1] = g;
            rgba[dof + 2] = b;
            rgba[dof + 3] = 255;
        }
    }
    Ok(Thumbnail {
        width: out_w,
        height: out_h,
        rgba,
    })
}

fn clamp_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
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
    fn nv12_conversion_handles_grey_white_black_and_bounds() {
        // 2x2 NV12: Y plane (4 bytes) + UV plane (2 bytes for 2x1 chroma).
        let make = |y: u8, u: u8, v: u8| vec![y, y, y, y, u, v];
        let grey = downscale_nv12(&make(126, 128, 128), 2, 2, 2, 2).unwrap();
        assert_eq!((grey.width, grey.height), (2, 2));
        assert_eq!(&grey.rgba[0..4], &[128, 128, 128, 255]);
        let white = downscale_nv12(&make(235, 128, 128), 2, 2, 2, 1).unwrap();
        assert_eq!(&white.rgba[0..4], &[255, 255, 255, 255]);
        let black = downscale_nv12(&make(16, 128, 128), 2, 2, 2, 1).unwrap();
        assert_eq!(&black.rgba[0..4], &[0, 0, 0, 255]);
        // Too-small buffer or bogus stride → explicit error, no panic.
        assert!(downscale_nv12(&[0u8; 3], 2, 2, 2, 2).is_err());
        assert!(downscale_nv12(&[0u8; 64], 4, 4, 2, 2).is_err());
    }

    #[test]
    fn downscale_rgb32_handles_both_stride_directions() {
        // 2x2 BGRX image: top-left pure red, bottom-right pure blue.
        let mut buf = vec![0u8; 2 * 2 * 4];
        buf[2] = 255; // top-left R
        buf[8 + 4] = 255; // bottom-right B
        let t = downscale_rgb32(&buf, 2, 2, 8, 2).unwrap();
        assert_eq!((t.width, t.height), (2, 2));
        assert_eq!(&t.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&t.rgba[12..16], &[0, 0, 255, 255]);
        // Negative stride (bottom-up): row 0 of memory becomes the bottom row.
        let mut flipped = vec![0u8; 2 * 2 * 4];
        flipped[8 + 2] = 255; // red at memory row 1 = image row 0 (bottom-up)
        let t2 = downscale_rgb32(&flipped, 2, 2, -8, 1).unwrap();
        assert_eq!((t2.width, t2.height), (1, 1));
        assert_eq!(&t2.rgba[0..4], &[255, 0, 0, 255]);
        assert!(downscale_rgb32(&[0u8; 4], 2, 2, 8, 2).is_err());
    }
}
