//! Real multi-segment verification (not part of the library API): capture the
//! live desktop, encode it into several short MP4 segments via the MF Sink Writer,
//! feed them into the ReplayRing, then losslessly stitch them into ONE playable
//! MP4 and re-demux it to prove continuity. Run:
//!   cargo run -p replay-buffer --example stitch_replay -- D:\leapa-test

use std::path::PathBuf;
use std::time::Instant;

use capture_engine::{AdapterLuidArg, DxgiDuplication, to_nv12};
use core_types::{BufferMode, EncoderConfig, Resolution, VideoCodec};
use encoder_mft::H264SinkWriter;
use replay_buffer::{BufferConfig, ReplayRing, assert_continuous_timing};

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
    let cfg = EncoderConfig {
        codec: VideoCodec::H264,
        fps: 30,
        bitrate_kbps: 6_000,
        resolution: Resolution {
            width: size.width,
            height: size.height,
        },
        ..EncoderConfig::default()
    };

    let dur_100ns = 10_000_000 / cfg.fps as i64;
    let seg_frames = 30u32; // 1s per segment
    let n_segments = 3usize; // ~3s replay across 3 GOP-aligned segments

    let mut ring = ReplayRing::new(BufferConfig {
        mode: BufferMode::Ram,
        window_seconds: 600,
        max_bytes: usize::MAX,
        hybrid_ram_cap_bytes: usize::MAX,
        disk_dir: out_dir.clone(),
    });
    ring.set_clock(0);

    let mut last_nv12: Option<Vec<u8>> = None;
    for seg in 0..n_segments {
        let seg_path = out_dir.join(format!("seg_{seg}.mp4"));
        let mut enc = H264SinkWriter::new(seg_path.to_str().unwrap(), &cfg)?;
        for f in 0..seg_frames {
            if let Ok(Some(fr)) = dup.capture(33) {
                last_nv12 = Some(to_nv12(
                    &fr.data,
                    fr.size.width as usize,
                    fr.size.height as usize,
                ));
            }
            let nv12 = last_nv12
                .clone()
                .or_else(|| {
                    (0..10)
                        .find_map(|_| dup.capture(50).ok().flatten())
                        .map(|f| to_nv12(&f.data, f.size.width as usize, f.size.height as usize))
                })
                .expect("no frame");
            last_nv12 = Some(nv12.clone());
            enc.write_nv12(
                &nv12,
                (seg as u32 * seg_frames + f) as i64 * dur_100ns,
                dur_100ns,
            )?;
        }
        enc.finish()?;
        let bytes = std::fs::read(&seg_path)?;
        ring.push(bytes, seg_frames as i64 * 1_000_000 / cfg.fps as i64)?;
        println!(
            "encoded segment {seg} -> {} bytes",
            std::fs::metadata(&seg_path)?.len()
        );
    }

    let merged = ring.merge()?;
    let total = assert_continuous_timing(&merged.samples)?;
    println!(
        "merged dims: {}x{} timescale={}",
        merged.width, merged.height, merged.timescale
    );
    println!(
        "merged: {} segments, {} samples, {} timescale-units (~{:.2}s), {} keyframes",
        ring.len(),
        merged.samples.len(),
        total,
        total as f64 / merged.timescale as f64,
        merged.samples.iter().filter(|s| s.is_sync).count()
    );

    let out = out_dir.join("stitched.mp4");
    let t = Instant::now();
    let stats = ring.export(&out)?;
    let meta = std::fs::metadata(&out)?;
    println!(
        "stitched {} segments -> {} samples -> {} ({} bytes) in {:?}",
        stats.segments,
        stats.total_samples,
        out.display(),
        meta.len(),
        t.elapsed()
    );

    // Prove the stitched file is a valid single MP4 by re-demuxing it.
    let back = replay_buffer::mp4::demux(&std::fs::read(&out)?)?;
    println!(
        "re-demux stitched: {} samples, {}x{}, avcC {} bytes, first-sample-is-key={}",
        back.samples.len(),
        back.width,
        back.height,
        back.avcc.len(),
        back.samples.first().map(|s| s.is_sync).unwrap_or(false)
    );
    assert_eq!(
        back.samples.len(),
        merged.samples.len(),
        "stitched sample count mismatch"
    );
    Ok(())
}
