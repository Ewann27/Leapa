//! # capture-engine
//! Frame acquisition via **DXGI Desktop Duplication** (`IDXGIOutputDuplication`),
//! bound to the monitor's **owning GPU adapter LUID** so a dual-GPU laptop does
//! not collapse to 4–6 FPS. Frames are copied into a pre-allocated staging
//! texture pool (never allocated per frame) and normalized to BGRA on the CPU.
//!
//! `BGRA -> NV12` and scaling are implemented here in CPU for correctness and
//! tests; the production path swaps in a GPU `ID3D11VideoProcessor` pass (slice
//! 2b) with identical output semantics.
//!
//! Anti-cheat: this is a documented, out-of-process OS API. No injection.

use core_types::Resolution;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    IDXGIAdapter, IDXGIDevice, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::Interface;

/// Staging textures kept in a ring so we never allocate during capture.
pub const POOL_SIZE: usize = 4;

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("no adapter with LUID {0:?}")]
    AdapterNotFound(AdapterLuidArg),
    #[error("DXGI call failed: {0}")]
    Dxgi(String),
    #[error("access denied by DRM / protected content")]
    AccessDenied,
}

/// LUID passed by value (avoids coupling to `os-win` in the hot path).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdapterLuidArg {
    pub high: i32,
    pub low: u32,
}

/// A CPU-side BGRA8 frame (stride == width * 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BgraFrame {
    pub size: Resolution,
    pub data: Vec<u8>,
    pub qpc_us: i64,
}

/// Owns the D3D device, duplication session and staging pool for one monitor.
pub struct DxgiDuplication {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: IDXGIOutput1,
    duplication: Option<IDXGIOutputDuplication>,
    pool: Vec<ID3D11Texture2D>,
    slot: usize,
    size: Resolution,
}

impl DxgiDuplication {
    /// Create a duplication session for `output_index` on the adapter with `luid`.
    pub fn new(luid: AdapterLuidArg, output_index: u32) -> Result<Self, CaptureError> {
        unsafe {
            let factory = CreateDXGIFactory1::<windows::Win32::Graphics::Dxgi::IDXGIFactory1>()
                .map_err(|e| CaptureError::Dxgi(format!("CreateDXGIFactory1: {e}")))?;

            // Find the adapter that owns this monitor (LUID binding).
            let mut target: Option<IDXGIAdapter> = None;
            let mut i = 0u32;
            while let Ok(ad) = factory.EnumAdapters1(i) {
                let desc = ad
                    .GetDesc1()
                    .map_err(|e| CaptureError::Dxgi(e.to_string()))?;
                if desc.AdapterLuid.HighPart == luid.high && desc.AdapterLuid.LowPart == luid.low {
                    target = Some(ad.cast().map_err(|e| CaptureError::Dxgi(e.to_string()))?);
                    break;
                }
                i += 1;
            }
            let adapter: IDXGIAdapter = target.ok_or(CaptureError::AdapterNotFound(luid))?;

            // D3D11 device bound to that adapter (BGRA support).
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let mut fl = D3D_FEATURE_LEVEL::default();
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE(std::ptr::null_mut()),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut fl),
                Some(&mut context),
            )
            .map_err(|e| CaptureError::Dxgi(format!("D3D11CreateDevice: {e}")))?;
            let device = device.unwrap();
            let context = context.unwrap();

            let output0 = adapter
                .EnumOutputs(output_index)
                .map_err(|e| CaptureError::Dxgi(format!("EnumOutputs: {e}")))?;
            let output: IDXGIOutput1 = output0
                .cast()
                .map_err(|e| CaptureError::Dxgi(e.to_string()))?;
            let odesc = output
                .GetDesc()
                .map_err(|e| CaptureError::Dxgi(e.to_string()))?;
            let size = Resolution {
                width: (odesc.DesktopCoordinates.right - odesc.DesktopCoordinates.left) as u32,
                height: (odesc.DesktopCoordinates.bottom - odesc.DesktopCoordinates.top) as u32,
            };

            let pool = (0..POOL_SIZE)
                .map(|_| create_staging(&device, size))
                .collect::<Result<Vec<_>, _>>()?;

            let mut this = Self {
                device,
                context,
                output,
                duplication: None,
                pool,
                slot: 0,
                size,
            };
            this.acquire_duplication()?;
            Ok(this)
        }
    }

    fn acquire_duplication(&mut self) -> Result<(), CaptureError> {
        unsafe {
            let dxgi_dev: IDXGIDevice = self
                .device
                .cast()
                .map_err(|e| CaptureError::Dxgi(e.to_string()))?;
            match self.output.DuplicateOutput(&dxgi_dev) {
                Ok(d) => {
                    self.duplication = Some(d);
                    Ok(())
                }
                Err(e) if e.code() == windows::core::HRESULT(0x80070005u32 as i32) => {
                    Err(CaptureError::AccessDenied)
                }
                Err(e) => Err(CaptureError::Dxgi(format!("DuplicateOutput: {e}"))),
            }
        }
    }

    pub fn size(&self) -> Resolution {
        self.size
    }

    /// Grab the next frame. `Ok(None)` = no new frame yet (timeout); returns a
    /// fresh BGRA copy. On `ACCESS_LOST` (mode change / RDP) the session is
    /// transparently re-acquired and `Ok(None)` is returned for the caller to
    /// retry — recording never silently stops.
    pub fn capture(&mut self, timeout_ms: u32) -> Result<Option<BgraFrame>, CaptureError> {
        let dup = self
            .duplication
            .as_ref()
            .ok_or_else(|| CaptureError::Dxgi("no duplication session".into()))?;
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        unsafe {
            if let Err(e) = dup.AcquireNextFrame(timeout_ms, &mut info, &mut resource) {
                if e.code() == DXGI_ERROR_WAIT_TIMEOUT {
                    return Ok(None);
                }
                if e.code() == DXGI_ERROR_ACCESS_LOST {
                    // Re-acquire and let the caller retry on the next tick.
                    self.duplication = None;
                    self.acquire_duplication()?;
                    return Ok(None);
                }
                return Err(CaptureError::Dxgi(format!("AcquireNextFrame: {e}")));
            }

            if info.LastPresentTime == 0 {
                // Mouse-only update; no new desktop pixels.
                let _ = dup.ReleaseFrame();
                return Ok(None);
            }

            let tex: ID3D11Texture2D = resource
                .unwrap()
                .cast()
                .map_err(|e| CaptureError::Dxgi(e.to_string()))?;

            let staging = self.pool[self.slot].clone();
            self.slot = (self.slot + 1) % POOL_SIZE;
            self.context.CopyResource(&staging, &tex);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| CaptureError::Dxgi(format!("Map: {e}")))?;

            let w = self.size.width as usize;
            let h = self.size.height as usize;
            let row = w * 4;
            let pitch = mapped.RowPitch as usize;
            let src = mapped.pData as *const u8;
            let mut data = vec![0u8; row * h];
            for y in 0..h {
                let s = src.add(y * pitch);
                let d = &mut data[y * row..y * row + row];
                d.copy_from_slice(std::slice::from_raw_parts(s, row));
            }
            self.context.Unmap(&staging, 0);
            let _ = dup.ReleaseFrame();

            Ok(Some(BgraFrame {
                size: self.size,
                data,
                qpc_us: info.LastPresentTime,
            }))
        }
    }
}

unsafe fn create_staging(
    device: &ID3D11Device,
    size: Resolution,
) -> Result<ID3D11Texture2D, CaptureError> {
    unsafe {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.width,
            Height: size.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT(DXGI_FORMAT_B8G8R8A8_UNORM.0),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .map_err(|e| CaptureError::Dxgi(format!("CreateTexture2D: {e}")))?;
        Ok(tex.unwrap())
    }
}

/// Convert a BGRA8 image to NV12 (Y plane + interleaved UV), BT.601 limited-ish.
/// Pure and unit-tested; the GPU video processor produces the equivalent layout.
pub fn to_nv12(bgra: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut out = vec![0u8; w * h + (w / 2) * (h / 2) * 2];
    let y_off = 0usize;
    let uv_off = w * h;
    for j in 0..h {
        for i in 0..w {
            let b = bgra[(j * w + i) * 4] as i32;
            let g = bgra[(j * w + i) * 4 + 1] as i32;
            let r = bgra[(j * w + i) * 4 + 2] as i32;
            let y = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
            out[y_off + j * w + i] = y.clamp(16, 235) as u8;
        }
    }
    for j in 0..(h / 2) {
        for i in 0..(w / 2) {
            let sample = |dx: usize, dy: usize| {
                let x = i * 2 + dx;
                let y = j * 2 + dy;
                let b = bgra[(y * w + x) * 4] as i32;
                let g = bgra[(y * w + x) * 4 + 1] as i32;
                let r = bgra[(y * w + x) * 4 + 2] as i32;
                let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
                let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
                (u.clamp(16, 240), v.clamp(16, 240))
            };
            // average the 2x2 block's chroma
            let (u0, v0) = sample(0, 0);
            let (u1, v1) = sample(1, 0);
            let (u2, v2) = sample(0, 1);
            let (u3, v3) = sample(1, 1);
            let u = (u0 + u1 + u2 + u3) / 4;
            let v = (v0 + v1 + v2 + v3) / 4;
            out[uv_off + (j * (w / 2) + i) * 2] = u as u8;
            out[uv_off + (j * (w / 2) + i) * 2 + 1] = v as u8;
        }
    }
    out
}

/// Bilinear scale of a BGRA8 image to `dst`. Pure and unit-tested.
pub fn scale_bilinear(src: &[u8], sw: usize, sh: usize, dst: Resolution) -> Vec<u8> {
    let (dw, dh) = (dst.width as usize, dst.height as usize);
    let mut out = vec![0u8; dw * dh * 4];
    let sx = sw as f32 / dw as f32;
    let sy = sh as f32 / dh as f32;
    for y in 0..dh {
        for x in 0..dw {
            let gx = (x as f32 + 0.5) * sx - 0.5;
            let gy = (y as f32 + 0.5) * sy - 0.5;
            let x0 = gx.floor().max(0.0) as usize;
            let y0 = gy.floor().max(0.0) as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let y1 = (y0 + 1).min(sh - 1);
            let fx = (gx - x0 as f32).clamp(0.0, 1.0);
            let fy = (gy - y0 as f32).clamp(0.0, 1.0);
            for c in 0..4 {
                let p00 = src[(y0 * sw + x0) * 4 + c] as f32;
                let p10 = src[(y0 * sw + x1) * 4 + c] as f32;
                let p01 = src[(y1 * sw + x0) * 4 + c] as f32;
                let p11 = src[(y1 * sw + x1) * 4 + c] as f32;
                let top = p00 * (1.0 - fx) + p10 * fx;
                let bot = p01 * (1.0 - fx) + p11 * fx;
                out[(y * dw + x) * 4 + c] = (top * (1.0 - fy) + bot * fy).round() as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_size_is_1_5x() {
        let (w, h) = (16usize, 8usize);
        let bgra = vec![0u8; w * h * 4];
        let nv = to_nv12(&bgra, w, h);
        assert_eq!(nv.len(), w * h + (w / 2) * (h / 2) * 2);
    }

    #[test]
    fn scale_preserves_solid_color() {
        let (w, h) = (4usize, 4usize);
        let mut bgra = vec![0u8; w * h * 4];
        for px in bgra.chunks_mut(4) {
            px.copy_from_slice(&[10, 20, 30, 255]);
        }
        let out = scale_bilinear(
            &bgra,
            w,
            h,
            Resolution {
                width: 8,
                height: 8,
            },
        );
        assert_eq!(&out[..4], &[10, 20, 30, 255]);
    }
}
