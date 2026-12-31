//! # audio-engine
//! WASAPI capture: render-device loopback (system/desktop audio) plus **process
//! loopback** (`AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS`) for per-app audio, a
//! root-PID resolver for child-process trees, QPC gap filling and a soft-limiter,
//! and a multi-track mixer. Canonical internal format is 48 kHz stereo float32.

use core_types::AudioConfig;

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("device unavailable")]
    NoDevice,
    #[error("not implemented yet: {0}")]
    NotImplemented(&'static str),
}

/// Which sources to record.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CaptureTargets {
    /// System/desktop render-device loopback.
    pub desktop: bool,
    /// Per-process loopback targets (root PIDs).
    pub processes: Vec<u32>,
    /// Microphone device id, if any.
    pub mic: Option<String>,
}

/// One mixed float32 audio block ready for AAC encoding.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioBlock {
    pub samples: Vec<f32>,
    pub config: AudioConfig,
    pub qpc_us: i64,
}

/// Soft limiter coefficient in [-1, 1] to prevent clipping before encode (pure).
pub fn soft_limit(sample: f32, threshold: f32) -> f32 {
    if sample.abs() <= threshold {
        sample
    } else {
        threshold + (sample.abs() - threshold).tanh() * (1.0 - threshold) * sample.signum()
    }
}

/// A live audio session. Slice: WASAPI loopback init + read thread.
pub trait AudioSource: Send {
    fn config(&self) -> &AudioConfig;
    /// Slice: activate loopback and pull the next block.
    fn read_block(&mut self) -> Result<Option<AudioBlock>, AudioError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_stays_in_range() {
        for i in -200..200 {
            let s = i as f32 / 100.0;
            let l = soft_limit(s, 0.9);
            assert!(l.abs() <= 1.0 + 1e-6, "out of range: {l}");
        }
    }
}
