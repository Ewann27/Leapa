//! Inspect a saved MP4's dimensions / sample count / fps (not part of the API).
//!   cargo run -p replay-buffer --example inspect_mp4 -- D:\leapa-test\clip.mp4

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("usage: inspect_mp4 <file>")?;
    let bytes = std::fs::read(&path)?;
    let v = replay_buffer::mp4::demux(&bytes)?;
    let total_units: u64 = v.samples.iter().map(|s| s.duration as u64).sum();
    let secs = total_units as f64 / v.timescale.max(1) as f64;
    let fps = if secs > 0.0 {
        v.samples.len() as f64 / secs
    } else {
        0.0
    };
    let keyframes = v.samples.iter().filter(|s| s.is_sync).count();
    println!(
        "{path}\n  {}x{}  samples={}  keyframes={}  timescale={}  duration={:.2}s  fps~{:.1}",
        v.width,
        v.height,
        v.samples.len(),
        keyframes,
        v.timescale,
        secs,
        fps
    );
    Ok(())
}
