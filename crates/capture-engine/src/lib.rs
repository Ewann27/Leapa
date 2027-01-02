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

use std::ffi::c_void;
use std::mem::ManuallyDrop;

use core_types::Resolution;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEX2D_VPIV,
    D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
    IDXGIAdapter, IDXGIDevice, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::{BOOL, Interface};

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

/// A pre-allocated BGRA8 frame (stride == width * 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BgraFrame {
    pub size: Resolution,
    pub data: Vec<u8>,
    pub qpc_us: i64,
}

/// A tightly-packed NV12 frame (stride == width), produced on the GPU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nv12Frame {
    pub size: Resolution,
    pub data: Vec<u8>,
    pub qpc_us: i64,
}

/// Descriptor of the hardware pointer shape composited onto the last frame
/// (returned by [`DxgiDuplication::last_pointer_shape`]) so callers can report
/// the live cursor without re-reading the shape buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointerInfo {
    /// 1 = MONOCHROME, 2 = COLOR, 4 = MASKED_COLOR.
    pub kind: u32,
    pub width: u32,
    pub height: u32,
    /// Frame-local top-left the shape was drawn at (already origin-adjusted).
    pub x: i32,
    pub y: i32,
}

/// Reusable GPU `ID3D11VideoProcessor` pipeline for one source->target size:
/// scales + color-converts BGRA -> NV12 on the GPU (no CPU per-pixel work).
struct VideoScaler {
    target: Resolution,
    /// Must outlive the processor + views (COM lifetime); not read after build.
    #[allow(dead_code)]
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    src: ID3D11Texture2D,
    in_view: ID3D11VideoProcessorInputView,
    nv12: ID3D11Texture2D,
    out_view: ID3D11VideoProcessorOutputView,
    staging: ID3D11Texture2D,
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
    /// Desktop-space origin of this output (non-zero for non-primary monitors);
    /// used to translate the hardware pointer position into frame-local coords.
    origin: (i32, i32),
    /// When true (default), the hardware cursor shape is composited onto each
    /// frame before it is returned. DXGI never bakes the cursor into the desktop
    /// texture — it must be drawn by the consumer.
    capture_cursor: bool,
    last_pointer: Option<PointerInfo>,
    /// DXGI sends the pointer shape only when the cursor *image* changes, so we
    /// cache the last shape + meta and keep drawing it while the cursor stays
    /// visible (e.g. a moving arrow has `PointerShapeBufferSize == 0`).
    cached_shape: Vec<u8>,
    cached_meta: Option<PointerShapeMeta>,
    /// Last cursor-free desktop BGRA, so a mouse-only update frame can re-emit a
    /// composited frame (a moving cursor over a static desktop still shows up).
    last_desktop: Option<Vec<u8>>,
    /// Lazily-built GPU scaler for the NV12 capture path (BGRA->NV12 + scale).
    scaler: Option<VideoScaler>,
    /// Last cursor-free scaled NV12, for mouse-only frames in the GPU path.
    last_nv12_gpu: Option<Vec<u8>>,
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
            // Read the descriptor from the base IDXGIOutput (IDXGIOutput1 in
            // windows 0.101 does not expose GetDesc).
            let odesc = output0
                .GetDesc()
                .map_err(|e| CaptureError::Dxgi(format!("GetDesc: {e}")))?;
            let origin = (odesc.DesktopCoordinates.left, odesc.DesktopCoordinates.top);
            let size = Resolution {
                width: (odesc.DesktopCoordinates.right - odesc.DesktopCoordinates.left) as u32,
                height: (odesc.DesktopCoordinates.bottom - odesc.DesktopCoordinates.top) as u32,
            };
            let output: IDXGIOutput1 = output0
                .cast()
                .map_err(|e| CaptureError::Dxgi(e.to_string()))?;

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
                origin,
                capture_cursor: true,
                last_pointer: None,
                cached_shape: Vec::new(),
                cached_meta: None,
                last_desktop: None,
                scaler: None,
                last_nv12_gpu: None,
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

    /// Enable/disable hardware-cursor compositing (default: enabled).
    pub fn set_capture_cursor(&mut self, enabled: bool) {
        self.capture_cursor = enabled;
        if !enabled {
            self.last_pointer = None;
            self.cached_meta = None;
        }
    }

    /// Descriptor of the pointer shape composited onto the most recent frame,
    /// or `None` if the cursor was hidden/absent or compositing is disabled.
    pub fn last_pointer_shape(&self) -> Option<PointerInfo> {
        self.last_pointer
    }

    /// Build (or rebuild) the GPU scaler for `target`.
    fn ensure_scaler(&mut self, target: Resolution) -> Result<(), CaptureError> {
        if self.scaler.as_ref().map(|s| s.target) == Some(target) {
            return Ok(());
        }
        let (sw, sh) = (self.size.width, self.size.height);
        let s = unsafe { Self::build_scaler(&self.device, sw, sh, target)? };
        self.scaler = Some(s);
        Ok(())
    }

    unsafe fn build_scaler(
        device: &ID3D11Device,
        sw: u32,
        sh: u32,
        target: Resolution,
    ) -> Result<VideoScaler, CaptureError> {
        let (tw, th) = (target.width, target.height);
        unsafe {
            let vdev: ID3D11VideoDevice = device
                .cast()
                .map_err(|e| CaptureError::Dxgi(format!("cast video device: {e}")))?;
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                InputWidth: sw,
                InputHeight: sh,
                OutputFrameRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                OutputWidth: tw,
                OutputHeight: th,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let enumerator = vdev
                .CreateVideoProcessorEnumerator(&content)
                .map_err(|e| CaptureError::Dxgi(format!("CreateVideoProcessorEnumerator: {e}")))?;
            let processor = vdev
                .CreateVideoProcessor(&enumerator, 0)
                .map_err(|e| CaptureError::Dxgi(format!("CreateVideoProcessor: {e}")))?;
            let src = make_texture(
                device,
                sw,
                sh,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                D3D11_USAGE_DEFAULT,
                D3D11_BIND_RENDER_TARGET.0 as u32,
                0,
            )?;
            let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: 0,
                    },
                },
            };
            let mut in_view: Option<ID3D11VideoProcessorInputView> = None;
            vdev.CreateVideoProcessorInputView(&src, &enumerator, &in_desc, Some(&mut in_view))
                .map_err(|e| CaptureError::Dxgi(format!("InputView: {e}")))?;
            let in_view = in_view.ok_or_else(|| CaptureError::Dxgi("null input view".into()))?;
            let nv12 = make_texture(
                device,
                tw,
                th,
                DXGI_FORMAT_NV12,
                D3D11_USAGE_DEFAULT,
                D3D11_BIND_RENDER_TARGET.0 as u32,
                0,
            )?;
            let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let mut out_view: Option<ID3D11VideoProcessorOutputView> = None;
            vdev.CreateVideoProcessorOutputView(&nv12, &enumerator, &out_desc, Some(&mut out_view))
                .map_err(|e| CaptureError::Dxgi(format!("OutputView: {e}")))?;
            let out_view = out_view.ok_or_else(|| CaptureError::Dxgi("null output view".into()))?;
            let staging = make_texture(
                device,
                tw,
                th,
                DXGI_FORMAT_NV12,
                D3D11_USAGE_STAGING,
                0,
                D3D11_CPU_ACCESS_READ.0 as u32,
            )?;
            Ok(VideoScaler {
                target,
                enumerator,
                processor,
                src,
                in_view,
                nv12,
                out_view,
                staging,
            })
        }
    }

    /// Grab the next frame as GPU-scaled NV12 at `target` resolution. Runs
    /// BGRA-to-NV12 conversion and scaling on `ID3D11VideoProcessor`, reading back
    /// only the already-scaled NV12. The hardware cursor is composited in NV12
    /// space after readback. Mirrors [`capture`]'s ACCESS_LOST / mouse-only /
    /// cursor-cache semantics.
    pub fn capture_nv12(
        &mut self,
        target: Resolution,
        timeout_ms: u32,
    ) -> Result<Option<Nv12Frame>, CaptureError> {
        self.ensure_scaler(target)?;
        // Self-heal: a previous ACCESS_LOST can leave the session empty; try to
        // re-acquire instead of failing with "no duplication session" forever.
        if self.duplication.is_none() {
            self.acquire_duplication()?;
        }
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
                    // Re-acquire; transient failures just retry on the next tick.
                    self.duplication = None;
                    self.scaler = None;
                    let _ = self.acquire_duplication();
                    return Ok(None);
                }
                return Err(CaptureError::Dxgi(format!("AcquireNextFrame: {e}")));
            }

            // Cache the pointer shape (delivered on mouse-move frames).
            let visible = info.PointerPosition.Visible.as_bool();
            if self.capture_cursor {
                if visible {
                    if info.PointerShapeBufferSize > 0 {
                        let mut shape_buf = vec![0u8; info.PointerShapeBufferSize as usize];
                        let mut required = 0u32;
                        let mut sinfo = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                        let got = dup.GetFramePointerShape(
                            info.PointerShapeBufferSize,
                            shape_buf.as_mut_ptr() as *mut c_void,
                            &mut required,
                            &mut sinfo,
                        );
                        if got.is_ok() && sinfo.Width > 0 && sinfo.Height > 0 {
                            self.cached_meta = Some(PointerShapeMeta {
                                kind: sinfo.Type,
                                width: sinfo.Width,
                                height: sinfo.Height,
                                pitch: sinfo.Pitch,
                            });
                            self.cached_shape = shape_buf;
                        }
                    }
                } else {
                    self.cached_meta = None;
                }
            }

            let (tw, th) = (target.width as usize, target.height as usize);
            let (sw, sh) = (self.size.width as i32, self.size.height as i32);
            let scale_pos = |x: i32, y: i32| -> (i32, i32) {
                let px = (x - self.origin.0) * tw as i32 / sw.max(1);
                let py = (y - self.origin.1) * th as i32 / sh.max(1);
                (px, py)
            };

            // Mouse-only update: re-emit the cached scaled NV12 + cursor.
            if info.LastPresentTime == 0 {
                let mut out: Option<Nv12Frame> = None;
                if self.capture_cursor
                    && visible
                    && let Some(meta) = self.cached_meta
                    && let Some(base) = self.last_nv12_gpu.clone()
                {
                    let (px, py) = scale_pos(
                        info.PointerPosition.Position.x,
                        info.PointerPosition.Position.y,
                    );
                    let mut data = base;
                    composite_cursor_nv12(&mut data, tw, th, px, py, &self.cached_shape, meta);
                    self.last_pointer = Some(PointerInfo {
                        kind: meta.kind,
                        width: meta.width,
                        height: meta.height,
                        x: px,
                        y: py,
                    });
                    out = Some(Nv12Frame {
                        size: target,
                        data,
                        qpc_us: info.LastMouseUpdateTime,
                    });
                } else {
                    self.last_pointer = None;
                }
                let _ = dup.ReleaseFrame();
                return Ok(out);
            }

            let tex: ID3D11Texture2D = resource
                .unwrap()
                .cast()
                .map_err(|e| CaptureError::Dxgi(e.to_string()))?;

            let scaler = self
                .scaler
                .as_ref()
                .ok_or_else(|| CaptureError::Dxgi("no scaler".into()))?;

            self.context.CopyResource(&scaler.src, &tex);
            let vctx: ID3D11VideoContext = self
                .context
                .cast()
                .map_err(|e| CaptureError::Dxgi(format!("cast video ctx: {e}")))?;
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: BOOL(1),
                OutputIndex: 0,
                InputFrameOrField: 0,
                PastFrames: 0,
                FutureFrames: 0,
                ppPastSurfaces: std::ptr::null_mut(),
                pInputSurface: ManuallyDrop::new(Some(scaler.in_view.clone())),
                ppFutureSurfaces: std::ptr::null_mut(),
                ppPastSurfacesRight: std::ptr::null_mut(),
                pInputSurfaceRight: ManuallyDrop::new(None),
                ppFutureSurfacesRight: std::ptr::null_mut(),
            };
            vctx.VideoProcessorBlt(&scaler.processor, &scaler.out_view, 0, &[stream])
                .map_err(|e| CaptureError::Dxgi(format!("VideoProcessorBlt: {e}")))?;
            self.context.CopyResource(&scaler.staging, &scaler.nv12);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&scaler.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| CaptureError::Dxgi(format!("Map nv12: {e}")))?;
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData as *const u8;
            let mut packed = vec![0u8; tw * th * 3 / 2];
            // Y plane.
            for y in 0..th {
                let s = std::slice::from_raw_parts(base.add(y * pitch), tw);
                packed[y * tw..y * tw + tw].copy_from_slice(s);
            }
            // UV plane (interleaved), at base + pitch*th, tw bytes per row.
            let uv_base = pitch * th;
            for j in 0..th / 2 {
                let s = std::slice::from_raw_parts(base.add(uv_base + j * pitch), tw);
                let di = tw * th + j * tw;
                packed[di..di + tw].copy_from_slice(s);
            }
            self.context.Unmap(&scaler.staging, 0);

            self.last_nv12_gpu = Some(packed.clone());
            self.last_pointer = None;
            if self.capture_cursor
                && visible
                && let Some(meta) = self.cached_meta
            {
                let (px, py) = scale_pos(
                    info.PointerPosition.Position.x,
                    info.PointerPosition.Position.y,
                );
                composite_cursor_nv12(&mut packed, tw, th, px, py, &self.cached_shape, meta);
                self.last_pointer = Some(PointerInfo {
                    kind: meta.kind,
                    width: meta.width,
                    height: meta.height,
                    x: px,
                    y: py,
                });
            }

            let _ = dup.ReleaseFrame();
            Ok(Some(Nv12Frame {
                size: target,
                data: packed,
                qpc_us: info.LastPresentTime,
            }))
        }
    }

    /// Grab the next frame. `Ok(None)` = no new frame yet (timeout); returns a
    /// fresh BGRA copy. On `ACCESS_LOST` (mode change / RDP) the session is
    /// transparently re-acquired and `Ok(None)` is returned for the caller to
    /// retry — recording never silently stops.
    pub fn capture(&mut self, timeout_ms: u32) -> Result<Option<BgraFrame>, CaptureError> {
        if self.duplication.is_none() {
            self.acquire_duplication()?;
        }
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
                    // Re-acquire; transient failures just retry on the next tick.
                    self.duplication = None;
                    self.last_pointer = None;
                    let _ = self.acquire_duplication();
                    return Ok(None);
                }
                return Err(CaptureError::Dxgi(format!("AcquireNextFrame: {e}")));
            }

            let w = self.size.width as usize;
            let h = self.size.height as usize;

            // Cache the pointer shape on EVERY acquired frame. DXGI delivers the
            // cursor image on mouse-only frames (LastPresentTime == 0) that carry
            // no new desktop pixels, so we must read the shape before deciding
            // whether there is desktop content to return.
            if self.capture_cursor {
                if info.PointerPosition.Visible.as_bool() {
                    if info.PointerShapeBufferSize > 0 {
                        let mut shape_buf = vec![0u8; info.PointerShapeBufferSize as usize];
                        let mut required = 0u32;
                        let mut sinfo = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                        let got = dup.GetFramePointerShape(
                            info.PointerShapeBufferSize,
                            shape_buf.as_mut_ptr() as *mut c_void,
                            &mut required,
                            &mut sinfo,
                        );
                        if got.is_ok() && sinfo.Width > 0 && sinfo.Height > 0 {
                            self.cached_meta = Some(PointerShapeMeta {
                                kind: sinfo.Type,
                                width: sinfo.Width,
                                height: sinfo.Height,
                                pitch: sinfo.Pitch,
                            });
                            self.cached_shape = shape_buf;
                        }
                    }
                } else {
                    // Cursor hidden: drop the cache so a reappearance refetches it.
                    self.cached_meta = None;
                }
            }

            // Mouse-only update: no new desktop pixels. If we hold a cached
            // desktop + cursor, re-emit a composited frame so a moving cursor
            // still shows on a static desktop; otherwise nothing new to encode.
            if info.LastPresentTime == 0 {
                let mut out: Option<BgraFrame> = None;
                if self.capture_cursor
                    && info.PointerPosition.Visible.as_bool()
                    && let Some(meta) = self.cached_meta
                    && let Some(base) = self.last_desktop.clone()
                {
                    let px = info.PointerPosition.Position.x - self.origin.0;
                    let py = info.PointerPosition.Position.y - self.origin.1;
                    let mut data = base;
                    composite_pointer(&mut data, w, h, px, py, &self.cached_shape, meta);
                    self.last_pointer = Some(PointerInfo {
                        kind: meta.kind,
                        width: meta.width,
                        height: meta.height,
                        x: px,
                        y: py,
                    });
                    out = Some(BgraFrame {
                        size: self.size,
                        data,
                        qpc_us: info.LastMouseUpdateTime,
                    });
                } else {
                    self.last_pointer = None;
                }
                let _ = dup.ReleaseFrame();
                return Ok(out);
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

            // Remember the cursor-free desktop for synthetic mouse frames.
            self.last_desktop = Some(data.clone());

            // Composite the cached cursor onto the desktop frame.
            self.last_pointer = None;
            if self.capture_cursor
                && info.PointerPosition.Visible.as_bool()
                && let Some(meta) = self.cached_meta
            {
                let px = info.PointerPosition.Position.x - self.origin.0;
                let py = info.PointerPosition.Position.y - self.origin.1;
                composite_pointer(&mut data, w, h, px, py, &self.cached_shape, meta);
                self.last_pointer = Some(PointerInfo {
                    kind: meta.kind,
                    width: meta.width,
                    height: meta.height,
                    x: px,
                    y: py,
                });
            }

            let _ = dup.ReleaseFrame();

            Ok(Some(BgraFrame {
                size: self.size,
                data,
                qpc_us: info.LastPresentTime,
            }))
        }
    }
}

unsafe fn make_texture(
    device: &ID3D11Device,
    w: u32,
    h: u32,
    format: DXGI_FORMAT,
    usage: windows::Win32::Graphics::Direct3D11::D3D11_USAGE,
    bind: u32,
    cpu: u32,
) -> Result<ID3D11Texture2D, CaptureError> {
    unsafe {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: usage,
            BindFlags: bind,
            CPUAccessFlags: cpu,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .map_err(|e| CaptureError::Dxgi(format!("CreateTexture2D: {e}")))?;
        tex.ok_or_else(|| CaptureError::Dxgi("null texture".into()))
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

const SHAPE_MONOCHROME: u32 = DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32;
const SHAPE_COLOR: u32 = DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32;
const SHAPE_MASKED_COLOR: u32 = DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32;

/// Shape metadata for [`composite_pointer`] (mirrors the DXGI fields we need).
#[derive(Debug, Clone, Copy)]
pub struct PointerShapeMeta {
    /// `DXGI_OUTDUPL_POINTER_SHAPE_TYPE` value (1 = MONOCHROME, 2 = COLOR, 4 = MASKED_COLOR).
    pub kind: u32,
    pub width: u32,
    pub height: u32,
    /// Row pitch in bytes of the shape's color (or 1bpp) rows.
    pub pitch: u32,
}

/// Composite a DXGI hardware pointer shape onto a BGRA8 frame at `px,py`
/// (frame-local, already origin-adjusted). Out-of-frame pixels are clipped.
///
/// `kind` is a `DXGI_OUTDUPL_POINTER_SHAPE_TYPE` value:
/// * `COLOR` (2) — 32bpp BGRA rows (stride `pitch`) with straight alpha.
/// * `MASKED_COLOR` (4) — BGRA color rows, then a trailing 1bpp AND mask
///   (`ceil(w/8)` bytes/row); a set mask bit means transparent.
/// * `MONOCHROME` (1) — 1bpp; set bits are drawn opaque black.
///
/// Pure and unit-tested; the hardware path feeds real shape buffers here.
pub fn composite_pointer(
    dst: &mut [u8],
    dw: usize,
    dh: usize,
    px: i32,
    py: i32,
    shape: &[u8],
    meta: PointerShapeMeta,
) {
    let (w, h, pitch) = (
        meta.width as usize,
        meta.height as usize,
        meta.pitch as usize,
    );
    match meta.kind {
        SHAPE_COLOR => {
            for y in 0..h {
                for x in 0..w {
                    let si = y * pitch + x * 4;
                    if si + 4 > shape.len() {
                        break;
                    }
                    blend_pixel(
                        dst,
                        dw,
                        dh,
                        px + x as i32,
                        py + y as i32,
                        [shape[si], shape[si + 1], shape[si + 2], shape[si + 3]],
                    );
                }
            }
        }
        SHAPE_MASKED_COLOR => {
            let mask_pitch = w.div_ceil(8);
            let mask_off = h * pitch;
            for y in 0..h {
                for x in 0..w {
                    let mi = mask_off + y * mask_pitch + x / 8;
                    if mi >= shape.len() {
                        continue;
                    }
                    if (shape[mi] >> (7 - (x % 8))) & 1 == 1 {
                        continue; // AND mask set => transparent
                    }
                    let si = y * pitch + x * 4;
                    if si + 4 > shape.len() {
                        break;
                    }
                    blend_pixel(
                        dst,
                        dw,
                        dh,
                        px + x as i32,
                        py + y as i32,
                        [shape[si], shape[si + 1], shape[si + 2], 255],
                    );
                }
            }
        }
        SHAPE_MONOCHROME => {
            let row_pitch = pitch.max(w.div_ceil(8));
            for y in 0..h {
                for x in 0..w {
                    let bi = y * row_pitch + x / 8;
                    if bi >= shape.len() {
                        continue;
                    }
                    if (shape[bi] >> (7 - (x % 8))) & 1 == 1 {
                        blend_pixel(dst, dw, dh, px + x as i32, py + y as i32, [0, 0, 0, 255]);
                    }
                }
            }
        }
        _ => {}
    }
}

/// Straight-alpha blend one BGRA pixel into `dst` at `(x,y)`, clipping to frame.
fn blend_pixel(dst: &mut [u8], dw: usize, dh: usize, x: i32, y: i32, bgra: [u8; 4]) {
    let [b, g, r, a] = bgra;
    if a == 0 || x < 0 || y < 0 {
        return;
    }
    let (x, y) = (x as usize, y as usize);
    if x >= dw || y >= dh {
        return;
    }
    let di = (y * dw + x) * 4;
    if di + 4 > dst.len() {
        return;
    }
    if a == 255 {
        dst[di] = b;
        dst[di + 1] = g;
        dst[di + 2] = r;
        dst[di + 3] = 255;
    } else {
        let ai = a as u32;
        let ia = 255 - ai;
        dst[di] = ((b as u32 * ai + dst[di] as u32 * ia) / 255) as u8;
        dst[di + 1] = ((g as u32 * ai + dst[di + 1] as u32 * ia) / 255) as u8;
        dst[di + 2] = ((r as u32 * ai + dst[di + 2] as u32 * ia) / 255) as u8;
        dst[di + 3] = 255;
    }
}

/// Standard 16:9 output presets for `--res`. Returns the target resolution for a
/// known name (`480p`/`720p`/`1080p`/`1440p`/`4k` + aliases), else `None`.
/// The caller treats `None` as "native" (no scaling) or an error.
pub fn resolution_preset(name: &str) -> Option<Resolution> {
    let (width, height) = match name.trim().to_ascii_lowercase().as_str() {
        "480p" | "sd" => (854, 480),
        "720p" | "hd" => (1280, 720),
        "1080p" | "1080" | "fhd" => (1920, 1080),
        "1440p" | "2k" | "qhd" => (2560, 1440),
        "4k" | "uhd" | "2160p" => (3840, 2160),
        _ => return None,
    };
    Some(Resolution { width, height })
}

/// Validate a capture/encode frame rate against the supported preset set.
pub fn fps_supported(fps: u32) -> bool {
    matches!(fps, 30 | 60 | 120) || (1..=240).contains(&fps)
}

/// Composite a DXGI pointer shape into a tightly-packed NV12 buffer (stride `w`,
/// Y plane then interleaved UV). Cursor stays at its pixel size; only its
/// position is pre-scaled by the caller. BT.601 coefficients match [`to_nv12`].
/// Pure + unit-tested. `px,py` are target-frame-local top-left, clipped.
pub fn composite_cursor_nv12(
    nv12: &mut [u8],
    w: usize,
    h: usize,
    px: i32,
    py: i32,
    shape: &[u8],
    meta: PointerShapeMeta,
) {
    let (cw, ch, pitch) = (
        meta.width as usize,
        meta.height as usize,
        meta.pitch as usize,
    );
    let y_size = w * h;
    if nv12.len() < y_size + (w / 2) * (h / 2) * 2 {
        return;
    }
    for cy in 0..ch {
        for cx in 0..cw {
            let (b, g, r, a) = match meta.kind {
                SHAPE_COLOR => {
                    let si = cy * pitch + cx * 4;
                    if si + 4 > shape.len() {
                        break;
                    }
                    (shape[si], shape[si + 1], shape[si + 2], shape[si + 3])
                }
                SHAPE_MASKED_COLOR => {
                    let mi = ch * pitch + cy * (cw.div_ceil(8)) + cx / 8;
                    if mi >= shape.len() {
                        continue;
                    }
                    if (shape[mi] >> (7 - (cx % 8))) & 1 == 1 {
                        continue;
                    }
                    let si = cy * pitch + cx * 4;
                    if si + 4 > shape.len() {
                        break;
                    }
                    (shape[si], shape[si + 1], shape[si + 2], 255)
                }
                SHAPE_MONOCHROME => {
                    let bi = cy * pitch.max(cw.div_ceil(8)) + cx / 8;
                    if bi >= shape.len() || (shape[bi] >> (7 - (cx % 8))) & 1 != 1 {
                        continue;
                    }
                    (0, 0, 0, 255)
                }
                _ => return,
            };
            if a == 0 {
                continue;
            }
            let fx = px + cx as i32;
            let fy = py + cy as i32;
            if fx < 0 || fy < 0 || fx >= w as i32 || fy >= h as i32 {
                continue;
            }
            let (fx, fy) = (fx as usize, fy as usize);
            // BT.601 limited-range luma/chroma from the cursor pixel.
            let y = (((66 * r as i32 + 129 * g as i32 + 25 * b as i32 + 128) >> 8) + 16) as u32;
            let u = (((-38 * r as i32 - 74 * g as i32 + 112 * b as i32 + 128) >> 8) + 128)
                .clamp(16, 240) as u32;
            let v = (((112 * r as i32 - 94 * g as i32 - 18 * b as i32 + 128) >> 8) + 128)
                .clamp(16, 240) as u32;
            let yi = fy * w + fx;
            if a == 255 {
                nv12[yi] = y as u8;
            } else {
                let ai = a as u32;
                let ia = 255 - ai;
                nv12[yi] = ((y * ai + nv12[yi] as u32 * ia) / 255) as u8;
            }
            // Chroma: write at the subsampled 2x2 block (interleaved UV plane).
            let ci = y_size + (fy / 2) * (w / 2) * 2 + (fx / 2) * 2;
            if ci + 2 <= nv12.len() {
                if a == 255 {
                    nv12[ci] = u as u8;
                    nv12[ci + 1] = v as u8;
                } else {
                    let ai = a as u32;
                    let ia = 255 - ai;
                    nv12[ci] = ((u * ai + nv12[ci] as u32 * ia) / 255) as u8;
                    nv12[ci + 1] = ((v * ai + nv12[ci + 1] as u32 * ia) / 255) as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_presets() {
        assert_eq!(
            resolution_preset("720p"),
            Some(Resolution {
                width: 1280,
                height: 720
            })
        );
        assert_eq!(
            resolution_preset("4K"),
            Some(Resolution {
                width: 3840,
                height: 2160
            })
        );
        assert_eq!(resolution_preset("bogus"), None);
    }

    #[test]
    fn cursor_nv12_writes_luma_and_chroma() {
        let (w, h) = (4usize, 4usize);
        let mut nv = vec![16u8; w * h + (w / 2) * (h / 2) * 2]; // flat dark
        // 2x2 opaque red COLOR cursor at (1,1).
        let mut shape = Vec::new();
        for _ in 0..4 {
            shape.extend_from_slice(&[0, 0, 255, 255]);
        }
        composite_cursor_nv12(&mut nv, w, h, 1, 1, &shape, meta(SHAPE_COLOR, 2, 2, 8));
        // (1,1) luma for red ~ 81 (BT601); must differ from the flat 16.
        assert!(nv[w + 1] > 40, "luma written: {}", nv[w + 1]);
        // chroma plane (starts at w*h) was touched near the block.
        let chroma = &nv[w * h..];
        assert!(chroma.iter().any(|&c| c != 16), "chroma changed");
    }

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

    fn at(w: usize, x: usize, y: usize) -> usize {
        (y * w + x) * 4
    }

    fn meta(kind: u32, w: u32, h: u32, pitch: u32) -> PointerShapeMeta {
        PointerShapeMeta {
            kind,
            width: w,
            height: h,
            pitch,
        }
    }

    fn blue_frame(w: usize, h: usize) -> Vec<u8> {
        let mut f = vec![0u8; w * h * 4];
        for px in f.chunks_mut(4) {
            px.copy_from_slice(&[255, 0, 0, 255]); // BGRA blue
        }
        f
    }

    #[test]
    fn color_shape_opaque_overwrites() {
        let mut frame = blue_frame(4, 4);
        // 2x2 fully-opaque red BGRA shape, pitch 8.
        let mut shape = Vec::new();
        for _ in 0..4 {
            shape.extend_from_slice(&[0, 0, 255, 255]); // B,G,R,A red
        }
        composite_pointer(&mut frame, 4, 4, 1, 1, &shape, meta(SHAPE_COLOR, 2, 2, 8));
        // (1,1) and (2,2) become red; (0,0) stays blue.
        assert_eq!(&frame[at(4, 1, 1)..at(4, 1, 1) + 4], &[0, 0, 255, 255]);
        assert_eq!(&frame[at(4, 2, 2)..at(4, 2, 2) + 4], &[0, 0, 255, 255]);
        assert_eq!(&frame[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn color_shape_alpha_blends() {
        let mut frame = blue_frame(2, 2);
        // 1x1 red at alpha 128 over blue -> ~ (127,0,128).
        let shape = vec![0, 0, 255, 128];
        composite_pointer(&mut frame, 2, 2, 0, 0, &shape, meta(SHAPE_COLOR, 1, 1, 4));
        let px = &frame[0..4];
        assert!(px[2] > 100 && px[2] < 150, "red channel blended: {}", px[2]);
        assert!(
            px[0] > 100 && px[0] < 150,
            "blue channel blended: {}",
            px[0]
        );
    }

    #[test]
    fn masked_color_respects_and_mask() {
        // 2x2: color all red, AND mask = 0b10 per row => left pixel transparent, right drawn.
        let mut frame = blue_frame(2, 2);
        let mut shape = Vec::new();
        for _ in 0..4 {
            shape.extend_from_slice(&[0, 0, 255, 255]);
        }
        // mask rows (w=2 -> 1 byte/row), bit7=left, bit6=right. 0b1000_0000 => left transparent.
        shape.push(0b1000_0000);
        shape.push(0b1000_0000);
        composite_pointer(
            &mut frame,
            2,
            2,
            0,
            0,
            &shape,
            meta(SHAPE_MASKED_COLOR, 2, 2, 8),
        );
        assert_eq!(&frame[0..4], &[255, 0, 0, 255]); // (0,0) masked out -> blue
        assert_eq!(&frame[at(2, 1, 0)..at(2, 1, 0) + 4], &[0, 0, 255, 255]); // (1,0) red
    }

    #[test]
    fn monochrome_set_bits_are_black() {
        let mut frame = blue_frame(2, 2);
        // 2x2, row bits 0b10 => left set (black), right clear (blue).
        let shape = vec![0b1000_0000, 0b1000_0000];
        composite_pointer(
            &mut frame,
            2,
            2,
            0,
            0,
            &shape,
            meta(SHAPE_MONOCHROME, 2, 2, 1),
        );
        assert_eq!(&frame[0..4], &[0, 0, 0, 255]); // black
        assert_eq!(&frame[at(2, 1, 0)..at(2, 1, 0) + 4], &[255, 0, 0, 255]);
    }

    #[test]
    fn offscreen_cursor_is_clipped() {
        let mut frame = blue_frame(4, 4);
        let mut shape = Vec::new();
        for _ in 0..4 {
            shape.extend_from_slice(&[0, 0, 255, 255]);
        }
        // Mostly off the top-left of the frame; must not panic and must draw only in-bounds.
        composite_pointer(&mut frame, 4, 4, -1, -1, &shape, meta(SHAPE_COLOR, 2, 2, 8));
        assert_eq!(&frame[at(4, 0, 0)..at(4, 0, 0) + 4], &[0, 0, 255, 255]);
    }
}
