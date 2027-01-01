//! Print video keyframe times (seconds) of a saved clip (smart-trim probe).
//! Run: cargo run -p replay-buffer --example keyframes -- <file.mp4>

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("usage: keyframes <file.mp4>")?;
    let bytes = std::fs::read(&path)?;
    let v = replay_buffer::mp4::demux(&bytes)?;
    let ts = v.timescale.max(1) as f64;
    let mut t = 0f64;
    let mut kf = Vec::new();
    for s in &v.samples {
        if s.is_sync {
            kf.push((t / ts * 1000.0).round() / 1000.0);
        }
        t += s.duration as f64;
    }
    println!(
        "{path}: timescale={} samples={} duration={:.3}s keyframes({})={:?}",
        v.timescale,
        v.samples.len(),
        t / ts,
        kf.len(),
        kf
    );
    Ok(())
}
