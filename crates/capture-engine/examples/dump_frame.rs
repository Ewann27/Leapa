//! Real-hardware verification for capture-engine (not part of the library API).
//! Captures one desktop frame via DXGI duplication on the monitor's owning GPU,
//! saves a PNG, and also exercises NV12 + scaling. Run:
//!   cargo run -p capture-engine --example dump_frame -- D:\\leapa-test

use std::path::PathBuf;

use capture_engine::{AdapterLuidArg, BgraFrame, DxgiDuplication, scale_bilinear, to_nv12};
use core_types::Resolution;

fn bgra_to_rgba(f: &BgraFrame) -> Vec<u8> {
    let mut out = f.data.clone();
    let mut i = 0usize;
    while i + 3 < out.len() {
        out.swap(i, i + 2);
        i += 4;
    }
    out
}

fn save_png(path: &PathBuf, w: u32, h: u32, rgba: &[u8]) -> std::io::Result<()> {
    let file = std::fs::File::create(path)?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(rgba)?;
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| ".".into()));
    std::fs::create_dir_all(&out_dir)?;

    let monitors = os_win::enumerate_monitors()?;
    let m = monitors.first().expect("no monitors");
    println!(
        "monitor 0: {}x{} @{}Hz vendor={:?} luid=({:#x},{:#x})",
        m.width(),
        m.height(),
        m.refresh_hz,
        m.vendor,
        m.owning_adapter.high,
        m.owning_adapter.low
    );

    let mut dup = DxgiDuplication::new(
        AdapterLuidArg {
            high: m.owning_adapter.high,
            low: m.owning_adapter.low,
        },
        0,
    )?;

    // Capture until a real desktop frame arrives (max ~2s).
    let frame = (0..20)
        .find_map(|_| dup.capture(100).ok().flatten())
        .expect("no frame captured (is a desktop session active?)");
    println!(
        "captured frame {}x{} ({} bytes BGRA)",
        frame.size.width,
        frame.size.height,
        frame.data.len()
    );

    let png = out_dir.join("leapa_frame_full.png");
    save_png(
        &png,
        frame.size.width,
        frame.size.height,
        &bgra_to_rgba(&frame),
    )?;
    println!("wrote {}", png.display());

    // Scaled 720p + NV12 sanity (proves the pure conversions run on real pixels).
    let scaled = scale_bilinear(
        &frame.data,
        frame.size.width as usize,
        frame.size.height as usize,
        Resolution {
            width: 1280,
            height: 720,
        },
    );
    let spng = out_dir.join("leapa_frame_720p.png");
    save_png(&spng, 1280, 720, &{
        let mut r = scaled.clone();
        let mut i = 0usize;
        while i + 3 < r.len() {
            r.swap(i, i + 2);
            i += 4;
        }
        r
    })?;
    println!("wrote {}", spng.display());

    let nv = to_nv12(
        &frame.data,
        frame.size.width as usize,
        frame.size.height as usize,
    );
    println!("nv12 bytes: {}", nv.len());
    Ok(())
}
