//! Hotfix regression probe: encode synthetic high-motion noise frames through
//! `H264SinkWriter` and report the real output bitrate vs the requested one.
//! Confirms the encoder rate-control parameters (Peak-Constrained VBR) keep AMD
//! AMF honest instead of overshooting MF_MT_AVG_BITRATE by ~2x.
//!
//! Run: cargo run -p encoder-mft --example bitrate_probe -- [kbps] [seconds] [fps]

use core_types::{EncoderConfig, EncoderVendor, RateControl, Resolution, VideoCodec};
use encoder_mft::H264SinkWriter;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let kbps: u32 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(12_000);
    let secs: u32 = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(6);
    let fps: u32 = std::env::args()
        .nth(3)
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    let (w, h) = (1920u32, 1080u32);
    let cfg = EncoderConfig {
        codec: VideoCodec::H264,
        vendor: EncoderVendor::Auto,
        rate_control: RateControl::Cbr,
        bitrate_kbps: kbps,
        fps,
        gop_seconds: 2.0,
        resolution: Resolution {
            width: w,
            height: h,
        },
    };
    let out = std::env::temp_dir().join("leapa_bitrate_probe.mp4");
    let _ = std::fs::remove_file(&out);
    let mut enc = H264SinkWriter::new(out.to_str().unwrap(), &cfg)?;
    let frames = fps * secs;
    let dur = 10_000_000i64 / fps as i64;
    let mut frame = vec![128u8; (w * h * 3 / 2) as usize];
    let mut state: u32 = 0x1234_5678;
    for i in 0..frames {
        // High-motion content: scroll random noise through the luma plane and
        // vary chroma a little (worst case for a rate-controlled encoder).
        for (n, y) in frame.iter_mut().take((w * h) as usize).enumerate() {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let shift = ((i / 2) as usize) % 4;
            *y = (state >> 24) as u8 ^ ((n + shift) as u8).wrapping_mul(7);
        }
        enc.write_nv12(&frame, i as i64 * dur, dur)?;
    }
    let n = enc.finish()?;
    let bytes = std::fs::metadata(&out)?.len();
    let mbps = bytes as f64 * 8.0 / secs as f64 / 1e6;
    println!(
        "bitrate_probe: requested {kbps} kbps, wrote {n} frames ({secs}s @ {fps}fps), file {} bytes -> {:.2} Mbps (ratio {:.2}x)",
        bytes,
        mbps,
        mbps * 1000.0 / kbps as f64
    );
    let _ = std::fs::remove_file(&out);
    Ok(())
}
