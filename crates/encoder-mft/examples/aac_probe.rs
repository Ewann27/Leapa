//! Probe the MF AAC-LC audio sink writer (per-track `mp4a` sidecar) and inspect
//! what it actually produces. Run:
//!   cargo run -p encoder-mft --example aac_probe -- D:\leapa-test

use encoder_mft::{AAC_MAX_BITRATE_KBPS, AAC_MIN_BITRATE_KBPS, AacTrackWriter};
use replay_buffer::mp4::{demux, demux_audio};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = std::path::PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| ".".into()));
    std::fs::create_dir_all(&out_dir)?;
    println!("AAC bitrate range: {AAC_MIN_BITRATE_KBPS}..={AAC_MAX_BITRATE_KBPS} kbps");
    let frames_total = 94 * 1024usize; // one 2.0 s segment's worth (94 AAC frames @ 48 kHz)
    for br in [
        64u32, 72, 80, 88, 96, 112, 128, 144, 160, 176, 192, 208, 224, 240, 256, 288, 320,
    ] {
        let path = out_dir.join(format!("leapa_aac_probe_{br}.mp4"));
        let p = path.to_str().unwrap();
        let mut w = match AacTrackWriter::new(p, br, 48_000, 2) {
            Ok(w) => w,
            Err(e) => {
                println!("bitrate {br} kbps: OPEN FAILED: {e}");
                continue;
            }
        };
        let mut fed = 0usize;
        let mut phase = 0u64;
        while fed < frames_total {
            let n = (frames_total - fed).min(480);
            let mut buf = Vec::with_capacity(n * 2);
            for _ in 0..n {
                let s =
                    0.3 * (std::f64::consts::TAU * 440.0 * phase as f64 / 48_000.0).sin() as f32;
                phase += 1;
                buf.push(s);
                buf.push(s);
            }
            w.write_f32(&buf)?;
            fed += n;
        }
        match w.finish() {
            Ok(n) => println!("bitrate {br} kbps: wrote {n} frames -> {}", path.display()),
            Err(e) => {
                println!("bitrate {br} kbps: FINISH FAILED: {e}");
                continue;
            }
        }
        let bytes = std::fs::read(&path)?;
        let txt = String::from_utf8_lossy(&bytes);
        let moov = txt.find("moov").unwrap_or(0);
        let mdat = txt.find("mdat").unwrap_or(0);
        let has_edts = txt.contains("edts");
        let has_elst = txt.contains("elst");
        let has_esds = txt.contains("esds");
        match demux_audio(&bytes) {
            Ok(a) => {
                let total: u64 = a.samples.iter().map(|s| s.duration as u64).sum();
                let mut durs: Vec<u32> = a.samples.iter().map(|s| s.duration).collect();
                durs.dedup();
                let sizes: Vec<usize> = a.samples.iter().map(|s| s.data.len()).collect();
                let first_entry: String =
                    a.entry.iter().take(8).map(|b| format!("{b:02X}")).collect();
                println!(
                    "  file={} bytes  faststart={}  edts={} elst={} esds={}",
                    bytes.len(),
                    moov < mdat,
                    has_edts,
                    has_elst,
                    has_esds
                );
                println!(
                    "  audio: timescale={} samples={} distinct_durations={:?} total_units={} ({:.3}s) entry[0..8]={} first_sample_bytes={}..{}",
                    a.timescale,
                    a.samples.len(),
                    durs,
                    total,
                    total as f64 / a.timescale as f64,
                    first_entry,
                    sizes.first().copied().unwrap_or(0),
                    sizes.last().copied().unwrap_or(0)
                );
            }
            Err(e) => println!("  DEMUX AUDIO FAILED: {e}"),
        }
        match demux(&bytes) {
            Ok(_) => println!("  unexpected: demux() found a video track"),
            Err(_) => println!("  video-only demux correctly rejects audio-only file"),
        }
    }
    Ok(())
}
