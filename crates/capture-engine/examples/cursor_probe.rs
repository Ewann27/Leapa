//! Real-hardware verification of hardware-cursor compositing (not part of the
//! library API). DXGI only delivers a pointer shape when the cursor *moves*, so
//! this probe nudges the system cursor with `SetCursorPos` (standard,
//! non-injecting Win32) to generate pointer-shape frames, then captures until a
//! shape is observed and writes a PNG of the composited frame. Run:
//!   cargo run -p capture-engine --example cursor_probe -- D:\leapa-test

use std::path::PathBuf;

use capture_engine::{AdapterLuidArg, DxgiDuplication};
use png::ColorType;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| ".".into()));
    std::fs::create_dir_all(&out_dir)?;

    let monitors = os_win::enumerate_monitors()?;
    let m = monitors.first().expect("no monitors");
    let mut dup = DxgiDuplication::new(
        AdapterLuidArg {
            high: m.owning_adapter.high,
            low: m.owning_adapter.low,
        },
        0,
    )?;
    let size = dup.size();
    println!("capture size {}x{}", size.width, size.height);

    // Remember where the cursor was so we can restore it.
    let mut start = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut start);
    }

    let mut seen = None;
    let mut saved_frame: Option<Vec<u8>> = None;
    // Sweep the cursor across a few points to force mouse-update frames.
    for step in 0..40 {
        let x = (size.width / 4 + (step % 8) * 40) as i32;
        let y = (size.height / 4 + (step / 8 % 5) * 40) as i32;
        unsafe {
            let _ = SetCursorPos(x, y);
        }
        if let Some(f) = dup.capture(50)?
            && let Some(pi) = dup.last_pointer_shape()
        {
            seen = Some(pi);
            saved_frame = Some(f.data);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }

    unsafe {
        let _ = SetCursorPos(start.x, start.y);
    }

    match (seen, saved_frame) {
        (Some(pi), Some(data)) => {
            println!(
                "POINTER SHAPE OBSERVED: kind={} (1=mono,2=color,4=masked) {}x{} at ({},{})",
                pi.kind, pi.width, pi.height, pi.x, pi.y
            );
            // Write a PNG of the composited frame to prove the cursor is drawn.
            let path = out_dir.join("cursor_probe.png");
            let mut file = std::fs::File::create(&path)?;
            let mut enc = png::Encoder::new(&mut file, size.width, size.height);
            enc.set_color(ColorType::Rgba);
            enc.set_compression(png::Compression::Fast);
            let mut w = enc.write_header()?;
            // BGRA -> RGBA
            let mut rgba = data.clone();
            for i in (0..rgba.len()).step_by(4) {
                rgba.swap(i, i + 2);
            }
            w.write_image_data(&rgba)?;
            println!("wrote composited frame -> {}", path.display());
            println!("CURSOR_OK");
        }
        _ => {
            println!("NO POINTER SHAPE OBSERVED (cursor may be off this monitor)");
        }
    }
    Ok(())
}
