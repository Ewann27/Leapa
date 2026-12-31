//! # clip-processor
//! Wraps the `ffmpeg-sidecar` binary for **explicit user actions only** — smart
//! trim, crop, multi-track mute/mix, and the Discord 20 MB two-pass compressor.
//! Never invoked in the live capture loop.

use core_types::{ExportPreset, TimeRange};

#[derive(Debug, thiserror::Error)]
pub enum ClipError {
    #[error("ffmpeg sidecar not found")]
    MissingBinary,
    #[error("processing failed: {0}")]
    Failed(String),
    #[error("not implemented yet: {0}")]
    NotImplemented(&'static str),
}

/// A job handed to ffmpeg.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportJob {
    pub input: String,
    pub output: String,
    pub trim: Option<TimeRange>,
    pub crop: Option<(u32, u32, u32, u32)>, // x,y,w,h
    pub preset: ExportPreset,
}

/// Target bitrate (kbps) for a 2-pass compress to fit `target_mb` in `dur_seconds`.
/// Pure math, tested now.
pub fn target_bitrate_kbps(target_mb: f32, dur_seconds: f32, audio_kbps: u32) -> u32 {
    if dur_seconds <= 0.0 {
        return 0;
    }
    let total_kbits = target_mb * 8.0 * 1024.0; // MB -> kilobits
    let video_kbits = (total_kbits / dur_seconds) - audio_kbps as f32;
    video_kbits.max(0.0) as u32
}

/// Build the ffmpeg crop filter string, enforcing even dimensions for H.264.
pub fn crop_filter(x: u32, y: u32, w: u32, h: u32) -> String {
    let ew = w - (w % 2);
    let eh = h - (h % 2);
    format!("crop={ew}:{eh}:{x}:{y}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitrate_is_positive() {
        let k = target_bitrate_kbps(20.0, 60.0, 128);
        assert!(k > 128);
    }

    #[test]
    fn crop_forces_even() {
        assert_eq!(crop_filter(0, 0, 1921, 1081), "crop=1920:1080:0:0");
    }
}
