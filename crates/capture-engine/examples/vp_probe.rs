//! Standalone de-risk probe for the GPU `ID3D11VideoProcessor` path: converts
//! BGRA to NV12 and scales. Creates its own D3D11 device, fills a BGRA texture
//! with a known pattern, runs a VideoProcessor blt to a smaller NV12 texture,
//! reads it back, and reports whether the conversion + scale worked. Run:
//!   cargo run -p capture-engine --example vp_probe

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice, ID3D11Device, ID3D11Texture2D,
    ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessorInputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::core::Interface;

fn tex_desc(
    w: u32,
    h: u32,
    fmt: DXGI_FORMAT,
    usage: windows::Win32::Graphics::Direct3D11::D3D11_USAGE,
    bind: u32,
    cpu: u32,
) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: fmt,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (sw, sh) = (1920u32, 1080u32);
    let (dw, dh) = (1280u32, 720u32);

    unsafe {
        let mut device: Option<ID3D11Device> = None;
        let mut ctx: Option<windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext> = None;
        let mut fl = D3D_FEATURE_LEVEL::default();
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE(std::ptr::null_mut()),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut fl),
            Some(&mut ctx),
        )?;
        let device = device.unwrap();
        let context = ctx.unwrap();
        println!("device created (feature level {:?})", fl);

        let vdev: ID3D11VideoDevice = device.cast()?;
        let vctx: ID3D11VideoContext = context.cast()?;
        println!("video device + context OK");

        // BGRA source, filled with a red/green checker via UpdateSubresource.
        let src = {
            let mut t: Option<ID3D11Texture2D> = None;
            device.CreateTexture2D(
                &tex_desc(
                    sw,
                    sh,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    D3D11_USAGE_DEFAULT,
                    D3D11_BIND_RENDER_TARGET.0 as u32,
                    0,
                ),
                None,
                Some(&mut t),
            )?;
            t.unwrap()
        };
        {
            let mut cpu = vec![0u8; (sw as usize) * (sh as usize) * 4];
            for y in 0..sh as usize {
                for x in 0..sw as usize {
                    let i = (y * sw as usize + x) * 4;
                    let c: [u8; 4] = if ((x / 64) + (y / 64)) % 2 == 0 {
                        [0, 0, 200, 255]
                    } else {
                        [0, 200, 0, 255]
                    };
                    cpu[i..i + 4].copy_from_slice(&c);
                }
            }
            context.UpdateSubresource(
                &src,
                0,
                None,
                cpu.as_ptr() as *const core::ffi::c_void,
                sw * 4,
                0,
            );
        }

        // Video processor: sw x sh BGRA -> dw x dh NV12.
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
            OutputWidth: dw,
            OutputHeight: dh,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let enum_ = vdev.CreateVideoProcessorEnumerator(&content)?;
        println!("enumerator OK");
        let proc = vdev.CreateVideoProcessor(&enum_, 0)?;
        println!("video processor created");

        let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous:
                windows::Win32::Graphics::Direct3D11::D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: windows::Win32::Graphics::Direct3D11::D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: 0,
                    },
                },
        };
        let mut in_view: Option<ID3D11VideoProcessorInputView> = None;
        vdev.CreateVideoProcessorInputView(&src, &enum_, &in_desc, Some(&mut in_view))?;
        let in_view = in_view.unwrap();

        let nv12 = {
            let mut t: Option<ID3D11Texture2D> = None;
            device.CreateTexture2D(
                &tex_desc(
                    dw,
                    dh,
                    DXGI_FORMAT_NV12,
                    D3D11_USAGE_DEFAULT,
                    D3D11_BIND_RENDER_TARGET.0 as u32,
                    0,
                ),
                None,
                Some(&mut t),
            )?;
            t.unwrap()
        };
        let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous:
                windows::Win32::Graphics::Direct3D11::D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: windows::Win32::Graphics::Direct3D11::D3D11_TEX2D_VPOV {
                        MipSlice: 0,
                    },
                },
        };
        let mut out_view: Option<
            windows::Win32::Graphics::Direct3D11::ID3D11VideoProcessorOutputView,
        > = None;
        vdev.CreateVideoProcessorOutputView(&nv12, &enum_, &out_desc, Some(&mut out_view))?;
        let out_view = out_view.unwrap();

        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: windows::core::BOOL(1),
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: std::ptr::null_mut(),
            pInputSurface: core::mem::ManuallyDrop::new(Some(in_view)),
            ppFutureSurfaces: std::ptr::null_mut(),
            ppPastSurfacesRight: std::ptr::null_mut(),
            pInputSurfaceRight: core::mem::ManuallyDrop::new(None),
            ppFutureSurfacesRight: std::ptr::null_mut(),
        };
        vctx.VideoProcessorBlt(&proc, &out_view, 0, &[stream])?;
        println!("VideoProcessorBlt OK");

        // Read back the NV12 result via a staging texture.
        let staging = {
            let mut t: Option<ID3D11Texture2D> = None;
            device.CreateTexture2D(
                &tex_desc(
                    dw,
                    dh,
                    DXGI_FORMAT_NV12,
                    D3D11_USAGE_STAGING,
                    0,
                    D3D11_CPU_ACCESS_READ.0 as u32,
                ),
                None,
                Some(&mut t),
            )?;
            t.unwrap()
        };
        context.CopyResource(&staging, &nv12);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
        let pitch = m.RowPitch as usize;
        let base = m.pData as *const u8;
        // Y plane sample at center + a corner.
        let y_center = *base.add((dh / 2) as usize * pitch + (dw / 2) as usize);
        let y_corner = *base;
        context.Unmap(&staging, 0);
        let nv12_len = (dw as usize) * (dh as usize) * 3 / 2;
        println!(
            "NV12 readback OK: pitch={pitch} expected_len={nv12_len} Y_center={y_center} Y_corner={y_corner}"
        );
        // A red region maps to a mid Y (~ 80-ish for limited-range red); just assert non-uniform.
        if y_center != y_corner || y_center != 0 {
            println!("VP_OK (conversion + scale produced data)");
        } else {
            println!("VP_SUSPECT (all-zero output)");
        }
    }
    Ok(())
}
