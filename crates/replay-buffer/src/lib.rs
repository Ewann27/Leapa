//! # replay-buffer
//! Compressed, GOP-aligned ring buffer holding the last N seconds of gameplay.
//! Supports RAM / Disk / Hybrid modes, pins bookmarks against eviction, and
//! exposes slice extraction that is GOP-aligned so a clip always starts at an IDR.

use core_types::{BufferMode, TimeRange};

#[derive(Debug, thiserror::Error)]
pub enum BufferError {
    #[error("requested range is older than the buffer")]
    Evicted,
    #[error("io error: {0}")]
    Io(String),
}

/// One GOP-aligned segment stored in the ring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub range: TimeRange,
    pub bytes: Vec<u8>,
    pub starts_with_keyframe: bool,
}

/// Ring configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct BufferConfig {
    pub mode: BufferMode,
    /// Rolling window length in seconds.
    pub window_seconds: u32,
    /// Max bytes to hold before evicting the oldest unpinned segment.
    pub max_bytes: usize,
}

impl Default for BufferConfig {
    fn default() -> Self {
        Self {
            mode: BufferMode::Hybrid,
            window_seconds: 120,
            max_bytes: 512 * 1024 * 1024,
        }
    }
}

/// Number of segments needed to cover `window_seconds` given a GOP length.
pub fn segments_for_window(window_seconds: u32, gop_seconds: f32) -> usize {
    if gop_seconds <= 0.0 {
        return 1;
    }
    ((window_seconds as f32 / gop_seconds).ceil() as usize).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_count() {
        assert_eq!(segments_for_window(120, 2.0), 60);
        assert_eq!(segments_for_window(10, 0.0), 1);
    }
}
