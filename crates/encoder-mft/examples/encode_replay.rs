//! End-to-end verification (not part of the library API): capture real desktop
//! frames via DXGI, convert to NV12, and encode a playable H.264 MP4 via the MF
//! Sink Writer. Run:
//!   cargo run -p encoder-mft --example encode_replay -- D:\leapa-test

use std::path::PathBuf;

use capture_engine::{AdapterLuidArg, DxgiDuplication, to_nv12};
use core_types::{EncoderConfig, Resolution, VideoCodec};
use encoder_mft::H264SinkWriter;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| ".".into()));
    std::fs::create_dir_all(&out_dir)?;
    let out_path = out_dir.join("replay.mp4");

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

    let cfg = EncoderConfig {
        codec: VideoCodec::H264,
        fps: 30,
        bitrate_kbps: 8_000,
        resolution: Resolution {
            width: size.width,
            height: size.height,
        },
        ..EncoderConfig::default()
    };
    let mut enc = H264SinkWriter::new(out_path.to_str().unwrap(), &cfg)?;

    let dur_100ns = 10_000_000 / cfg.fps as i64;
    let mut last_nv12: Option<Vec<u8>> = None;
    let frames = 90; // ~3 seconds
    for i in 0..frames {
        if let Ok(Some(f)) = dup.capture(33) {
            last_nv12 = Some(to_nv12(
                &f.data,
                f.size.width as usize,
                f.size.height as usize,
            ));
        }
        // On a static desktop DXGI yields no new frame; reuse the last one so we
        // still produce a continuous, valid clip.
        let nv12 = last_nv12
            .clone()
            .or_else(|| {
                // Try a bit harder for the very first frame.
                (0..10)
                    .find_map(|_| dup.capture(50).ok().flatten())
                    .map(|f| to_nv12(&f.data, f.size.width as usize, f.size.height as usize))
            })
            .expect("could not acquire any frame");
        last_nv12 = Some(nv12.clone());
        enc.write_nv12(&nv12, i as i64 * dur_100ns, dur_100ns)?;
    }

    let written = enc.finish()?;
    let meta = std::fs::metadata(&out_path)?;
    println!(
        "wrote {written} frames -> {} ({} bytes)",
        out_path.display(),
        meta.len()
    );
    Ok(())
}
