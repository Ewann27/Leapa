//! Structurally inspect a saved MP4: video track + every `mp4a` audio track.
//! Run:
//!   cargo run -p replay-buffer --example inspect_multitrack -- D:\leapa-test\clip.mp4

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("usage: inspect_multitrack <file>")?;
    let bytes = std::fs::read(&path)?;
    let txt = String::from_utf8_lossy(&bytes);
    let moov = txt.find("moov");
    let mdat = txt.find("mdat");
    println!(
        "{path}  ({} bytes)\n  faststart: moov@{} mdat@{} -> {}",
        bytes.len(),
        moov.unwrap_or(0),
        mdat.unwrap_or(0),
        if moov.unwrap_or(usize::MAX) < mdat.unwrap_or(0) {
            "moov before mdat (faststart)"
        } else {
            "NOT faststart"
        }
    );

    let v = replay_buffer::mp4::demux(&bytes)?;
    let v_units: u64 = v.samples.iter().map(|s| s.duration as u64).sum();
    let v_secs = v_units as f64 / v.timescale.max(1) as f64;
    let kf = v.samples.iter().filter(|s| s.is_sync).count();
    println!(
        "  track 1 (video): {}x{} entry={} timescale={} samples={} keyframes={} duration={:.3}s fps~{:.2} config={} bytes",
        v.width,
        v.height,
        String::from_utf8_lossy(&v.entry_type),
        v.timescale,
        v.samples.len(),
        kf,
        v_secs,
        if v_secs > 0.0 {
            v.samples.len() as f64 / v_secs
        } else {
            0.0
        },
        v.avcc.len()
    );

    match replay_buffer::mp4::demux_audio_tracks(&bytes) {
        Ok(tracks) => {
            println!("  audio tracks: {}", tracks.len());
            for (i, a) in tracks.iter().enumerate() {
                let units: u64 = a.samples.iter().map(|s| s.duration as u64).sum();
                let secs = units as f64 / a.timescale.max(1) as f64;
                let entry_type = if a.entry.len() >= 8 {
                    String::from_utf8_lossy(&a.entry[4..8]).to_string()
                } else {
                    "?".into()
                };
                let has_esds = a.entry.windows(4).any(|w| w == b"esds");
                let total_bytes: usize = a.samples.iter().map(|s| s.data.len()).sum();
                let mut durs: Vec<u32> = a.samples.iter().map(|s| s.duration).collect();
                durs.sort_unstable();
                durs.dedup();
                println!(
                    "  audio track {i} (MP4 track {}): entry={entry_type} esds={has_esds} entry_bytes={} timescale={} samples={} durations={:?} duration={:.3}s total={} bytes avg={} B/frame",
                    i + 2,
                    a.entry.len(),
                    a.timescale,
                    a.samples.len(),
                    durs,
                    secs,
                    total_bytes,
                    if a.samples.is_empty() {
                        0
                    } else {
                        total_bytes / a.samples.len()
                    }
                );
            }
        }
        Err(e) => println!("  audio tracks: none ({e})"),
    }

    // Every track's timeline should start at 0 and be gap-free: printing the
    // last sample end is enough for the human check.
    Ok(())
}
