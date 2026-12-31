//! Microphone capture (default or named capture endpoint), canonical 48 kHz
//! stereo float32 with an on/off toggle and a 0 %–200 % gain stage that runs
//! through the existing [`soft_limit`] limiter.
//!
//! Gain is applied entirely in our float pipeline — the Windows system mixer
//! volume is never touched. If another application holds the microphone in
//! Exclusive Mode, shared-mode init fails with `AUDCLNT_E_DEVICE_IN_USE`
//! (`0x8889000A`); that is surfaced as [`AudioError::MicrophoneExclusiveMode`]
//! so the UI can show a clear warning and keep recording the other tracks.

use core_types::AudioConfig;
use windows::Win32::Media::Audio::{
    AUDCLNT_E_DEVICE_IN_USE, IAudioClient, IMMDeviceEnumerator, eCapture, eConsole,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::PCWSTR;

use crate::stream::{CaptureStream, ComGuard};
use crate::timeline::TimelineStats;
use crate::{AudioBlock, AudioError, AudioSource, soft_limit};

/// Gain bounds: 0 % (muted gain stage, stream keeps running) to 200 %.
pub const MIN_MIC_GAIN: f32 = 0.0;
pub const MAX_MIC_GAIN: f32 = 2.0;
/// Soft-limiter threshold for the mic gain stage (existing `soft_limit`).
pub const LIMITER_THRESHOLD: f32 = 0.9;

/// Clamp a gain multiplier into `[MIN_MIC_GAIN, MAX_MIC_GAIN]`
/// (NaN falls back to unity).
pub fn clamp_gain(gain: f32) -> f32 {
    if gain.is_nan() {
        1.0
    } else {
        gain.clamp(MIN_MIC_GAIN, MAX_MIC_GAIN)
    }
}

/// One mic sample through the gain stage + soft limiter. Pure; unit-tested.
pub fn apply_gain(sample: f32, gain: f32) -> f32 {
    soft_limit(sample * clamp_gain(gain), LIMITER_THRESHOLD)
}

/// Map a shared-mode mic `Initialize` HRESULT to an `AudioError`.
/// `AUDCLNT_E_DEVICE_IN_USE` means another app holds the device in Exclusive
/// Mode: return the dedicated warning variant instead of a raw HRESULT.
pub fn classify_mic_init_error(code: i32) -> AudioError {
    if code == AUDCLNT_E_DEVICE_IN_USE.0 {
        AudioError::MicrophoneExclusiveMode
    } else {
        AudioError::Wasapi(code)
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A live microphone capture stream (canonical 48 kHz stereo float32).
pub struct MicCapture {
    stream: CaptureStream,
    /// Balances the MTA init done in `open`.
    _com: ComGuard,
    gain: f32,
    enabled: bool,
}

impl MicCapture {
    /// Open the default capture endpoint (`eCapture` / `eConsole`).
    pub fn open_default() -> Result<Self, AudioError> {
        Self::open(None)
    }

    /// Open `device_id` (a WASAPI endpoint id string) or, with `None`, the
    /// default capture endpoint. Initializes COM (MTA) on this thread until drop.
    pub fn open(device_id: Option<&str>) -> Result<Self, AudioError> {
        let com = ComGuard::mta();
        let client = activate_capture_client(device_id)?;
        let stream = unsafe { CaptureStream::start(client, 0, AudioConfig::default()) }
            .map_err(|e| classify_mic_init_error(e.code().0))?;
        Ok(Self {
            stream,
            _com: com,
            gain: 1.0,
            enabled: true,
        })
    }

    /// Next canonical 10 ms block (gain + limiter applied; zeros while toggled off).
    pub fn read_block_timeout(
        &mut self,
        timeout_ms: u32,
    ) -> Result<Option<AudioBlock>, AudioError> {
        let block = self.stream.read_block_timeout(timeout_ms)?;
        Ok(block.map(|mut b| {
            if self.enabled {
                for s in &mut b.samples {
                    *s = apply_gain(*s, self.gain);
                }
            } else {
                b.samples.fill(0.0);
            }
            b
        }))
    }

    /// Set the gain multiplier, clamped to 0.0–2.0 (0 %–200 %; 1.0 = 100 %).
    pub fn set_gain(&mut self, gain: f32) {
        self.gain = clamp_gain(gain);
    }

    /// Set the gain from a percentage, clamped to 0–200 %.
    pub fn set_gain_percent(&mut self, percent: f32) {
        self.gain = clamp_gain(percent / 100.0);
    }

    /// Current gain multiplier (0.0–2.0).
    pub fn gain(&self) -> f32 {
        self.gain
    }

    /// Toggle mic capture on/off: off emits silence blocks on the same QPC
    /// timeline (the device stays open, so toggling back is instant).
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn stats(&self) -> TimelineStats {
        self.stream.timeline().stats()
    }
}

/// CoCreate the enumerator and activate `IAudioClient` on the requested capture endpoint.
fn activate_capture_client(device_id: Option<&str>) -> Result<IAudioClient, AudioError> {
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(
            &crate::clsid_mm_device_enumerator(),
            None,
            CLSCTX_INPROC_SERVER,
        )
        .map_err(|_| AudioError::NoDevice)?;
        let device = match device_id {
            Some(id) => {
                let w = wide(id);
                enumerator
                    .GetDevice(PCWSTR(w.as_ptr()))
                    .map_err(|_| AudioError::NoDevice)?
            }
            None => enumerator
                .GetDefaultAudioEndpoint(eCapture, eConsole)
                .map_err(|_| AudioError::NoDevice)?,
        };
        device
            .Activate(CLSCTX_INPROC_SERVER, None)
            .map_err(|_| AudioError::NoDevice)
    }
}

impl AudioSource for MicCapture {
    fn config(&self) -> &AudioConfig {
        self.stream.timeline().config()
    }

    fn read_block(&mut self) -> Result<Option<AudioBlock>, AudioError> {
        loop {
            if let Some(block) = self.read_block_timeout(1_000)? {
                return Ok(Some(block));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_is_clamped_to_zero_two_hundred_percent() {
        assert_eq!(clamp_gain(-1.0), 0.0);
        assert_eq!(clamp_gain(0.5), 0.5);
        assert_eq!(clamp_gain(2.0), 2.0);
        assert_eq!(clamp_gain(9.0), 2.0);
        assert_eq!(clamp_gain(f32::INFINITY), 2.0);
        assert_eq!(clamp_gain(f32::NEG_INFINITY), 0.0);
        assert_eq!(clamp_gain(f32::NAN), 1.0);
    }

    #[test]
    fn zero_gain_is_silence_and_unity_passes_below_threshold() {
        assert_eq!(apply_gain(0.8, 0.0), 0.0);
        assert_eq!(apply_gain(0.5, 1.0), 0.5);
        assert_eq!(apply_gain(-0.5, 1.0), -0.5);
    }

    #[test]
    fn gain_twice_is_limited_not_clipped() {
        let s = apply_gain(0.8, 2.0);
        // 0.8 * 2 = 1.6 -> soft_limit above threshold 0.9.
        assert!(s > 0.9 && s < 1.0, "limited sample {s}");
        assert_eq!(s, soft_limit(1.6, LIMITER_THRESHOLD));
        // Full-scale input at 200 % never exceeds 1.0 either.
        for i in -300..=300 {
            let x = i as f32 / 100.0;
            let y = apply_gain(x, 2.0);
            assert!(y.abs() <= 1.0 + 1e-6, "{x} -> {y}");
        }
    }

    #[test]
    fn exclusive_mode_contention_maps_to_its_own_warning() {
        let e = classify_mic_init_error(AUDCLNT_E_DEVICE_IN_USE.0);
        assert!(matches!(e, AudioError::MicrophoneExclusiveMode));
        assert!(e.is_exclusive_mode_blocked());
        assert!(e.to_string().to_lowercase().contains("exclusive mode"));
        // Any other failure stays a raw WASAPI error.
        let code = 0x88890008u32 as i32;
        let other = classify_mic_init_error(code);
        assert!(matches!(other, AudioError::Wasapi(c) if c == code));
        assert!(!other.is_exclusive_mode_blocked());
    }
}
