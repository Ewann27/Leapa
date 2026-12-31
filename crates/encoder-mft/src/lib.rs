//! # encoder-mft
//! Live video encoding via Windows Media Foundation **async hardware MFT**
//! (NVENC / AMF / Intel QSV, auto-detected), codecs H.264/HEVC/AV1, dynamic
//! bitrate via `ICodecAPI`, and forced IDR/GOP every 1–2 s. NEVER silently stops
//! recording — a hardware failure raises a visible fallback via `IpcEvent::EncoderFallback`.

use core_types::{EncoderConfig, EncoderVendor};

#[derive(Debug, thiserror::Error)]
pub enum EncoderError {
    #[error("no hardware encoder found")]
    NoHardware,
    #[error("encode failed: {0}")]
    Failed(String),
    #[error("not implemented yet: {0}")]
    NotImplemented(&'static str),
}

/// An encoded access unit (one frame's bitstream slice).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessUnit {
    pub bytes: Vec<u8>,
    pub is_keyframe: bool,
    pub pts_us: i64,
}

/// Fallback order when the preferred vendor is unavailable (pure, tested now).
pub fn fallback_chain(preferred: EncoderVendor) -> Vec<EncoderVendor> {
    use EncoderVendor::*;
    match preferred {
        Auto => vec![Nvenc, Amf, Qsv, Software],
        Nvenc => vec![Nvenc, Amf, Qsv, Software],
        Amf => vec![Amf, Nvenc, Qsv, Software],
        Qsv => vec![Qsv, Nvenc, Amf, Software],
        Software => vec![Software],
    }
}

/// How many frames between forced keyframes, from a GOP duration and fps.
pub fn keyframe_interval(cfg: &EncoderConfig) -> u32 {
    (cfg.gop_seconds * cfg.fps as f32).round().max(1.0) as u32
}

/// A live encoder instance. Slice: MF source reader/sink writer + MFT activation.
pub trait VideoEncoder: Send {
    fn config(&self) -> &EncoderConfig;
    /// Slice: submit an encoded AU.
    fn encode(&mut self, frame: &[u8], pts_us: i64) -> Result<Option<AccessUnit>, EncoderError>;
    /// Slice: runtime bitrate change via ICodecAPI.
    fn set_bitrate(&mut self, kbps: u32) -> Result<(), EncoderError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_chain_ends_in_software() {
        let c = fallback_chain(EncoderVendor::Auto);
        assert_eq!(c.last(), Some(&EncoderVendor::Software));
    }

    #[test]
    fn keyframe_interval_math() {
        let cfg = EncoderConfig {
            fps: 60,
            gop_seconds: 2.0,
            ..EncoderConfig::default()
        };
        assert_eq!(keyframe_interval(&cfg), 120);
    }
}
