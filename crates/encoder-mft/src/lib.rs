//! # encoder-mft
//! Live video encoding via **Windows Media Foundation**. This slice uses the
//! MF **Sink Writer** with an H.264 output type, which automatically selects the
//! **hardware H.264 encoder MFT** (NVENC / AMF / Intel QSV) when present and
//! falls back to the software MFT otherwise — yielding a real, playable MP4.
//!
//! Design: the replay ring (slice 4) drives short Sink Writer sessions so it can
//! keep rolling GOP-aligned segments. A direct async-MFT + custom MKV muxer is a
//! later optimization (see `docs/ARCHITECTURE` notes); the public API here is
//! codec/vendor/health-event oriented so the swap is transparent to callers.
//!
//! NEVER silently stops: init/encode failures return typed errors the daemon
//! turns into `IpcEvent::EncoderFallback`.

pub mod thumb;

pub use thumb::{Thumbnail, grab_thumbnail_rgba};

use core_types::{EncoderConfig, EncoderVendor};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMaxBitRate, CODECAPI_AVEncCommonMeanBitRate,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVGOPSize, IMFActivate, IMFAttributes,
    IMFByteStream, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSinkWriter, MF_LOW_LATENCY,
    MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_ALL_SAMPLES_INDEPENDENT, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FIXED_SIZE_SAMPLES, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_LEVEL,
    MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SAMPLE_SIZE, MF_MT_SUBTYPE,
    MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_VERSION, MFAudioFormat_AAC, MFAudioFormat_Float,
    MFCreateAttributes, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFCreateSinkWriterFromURL, MFMediaType_Audio, MFMediaType_Video, MFStartup,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE, MFT_REGISTER_TYPE_INFO, MFTEnumEx,
    MFVideoFormat_AV1, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    eAVEncCommonRateControlMode_CBR,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::core::{GUID, PCWSTR};

#[derive(Debug, thiserror::Error)]
pub enum EncoderError {
    #[error("no hardware encoder found (would fall back)")]
    NoHardware,
    #[error("codec {0} not supported by any hardware encoder on this adapter")]
    Unsupported(String),
    #[error("media foundation error: {0}")]
    MF(String),
    #[error("encode failed: {0}")]
    Failed(String),
}

/// Which hardware video codecs this machine's encoders advertise. Detected via
/// `MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EncoderCaps {
    pub h264: bool,
    pub hevc: bool,
    pub av1: bool,
    /// True if at least one hardware video encoder was enumerated.
    pub any_hardware: bool,
}

impl EncoderCaps {
    pub fn supports(&self, codec: core_types::VideoCodec) -> bool {
        use core_types::VideoCodec::*;
        match codec {
            H264 => self.h264,
            Hevc => self.hevc,
            Av1 => self.av1,
        }
    }
}

/// True if a hardware video encoder exists that outputs `subtype` (e.g. H264).
/// Uses `MFTEnumEx` with an output-type filter — the documented way to test for
/// a codec without activating each MFT (the raw activate attributes do not
/// expose `MF_MT_SUBTYPE`).
fn hw_encoder_for(subtype: &GUID) -> bool {
    unsafe {
        let info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: *subtype,
        };
        let mut pp: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count: u32 = 0;
        let r = MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE,
            None,
            Some(&info),
            &mut pp,
            &mut count,
        );
        let ok = r.is_ok() && count > 0;
        if !pp.is_null() {
            CoTaskMemFree(Some(pp as *const core::ffi::c_void));
        }
        ok
    }
}

/// Enumerate hardware video encoders and report which codecs they advertise.
/// Never panics; on any MF failure returns all-false (callers fall back).
pub fn detect_encoder_caps() -> EncoderCaps {
    unsafe {
        let _ = MFStartup(MF_VERSION, 0);
    }
    let h264 = hw_encoder_for(&MFVideoFormat_H264);
    let hevc = hw_encoder_for(&MFVideoFormat_HEVC);
    let av1 = hw_encoder_for(&MFVideoFormat_AV1);
    EncoderCaps {
        h264,
        hevc,
        av1,
        any_hardware: h264 || hevc || av1,
    }
}

/// Return `Ok(())` if a hardware encoder for `codec` exists, else a typed
/// [`EncoderError::Unsupported`] so callers can fall back cleanly.
pub fn check_codec(codec: core_types::VideoCodec) -> Result<(), EncoderError> {
    let caps = detect_encoder_caps();
    if caps.supports(codec) {
        Ok(())
    } else {
        Err(EncoderError::Unsupported(format!("{codec:?}")))
    }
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

/// A running MF Sink Writer H.264 session writing NV12 frames to an MP4 file.
pub struct H264SinkWriter {
    sink: IMFSinkWriter,
    stream: u32,
    nv12_len: u32,
    frames_written: u64,
}

impl H264SinkWriter {
    /// Open an MP4 at `path` and configure an H.264 output + NV12 input stream.
    pub fn new(path: &str, cfg: &EncoderConfig) -> Result<Self, EncoderError> {
        unsafe {
            // One-time process init (already-inited returns a benign error).
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, 0).map_err(|e| EncoderError::MF(format!("MFStartup: {e}")))?;

            let wide = utf16z(path);
            let mut attrs_opt: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs_opt, 1)
                .map_err(|e| EncoderError::MF(format!("MFCreateAttributes: {e}")))?;
            let attrs = attrs_opt.unwrap();
            attrs
                .SetUINT32(&MF_LOW_LATENCY, 1)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            attrs
                .SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)
                .map_err(|e| EncoderError::MF(e.to_string()))?;

            let sink: IMFSinkWriter = MFCreateSinkWriterFromURL(
                PCWSTR(wide.as_ptr()),
                None::<&IMFByteStream>,
                Some(&attrs),
            )
            .map_err(|e| EncoderError::MF(format!("CreateSinkWriter: {e}")))?;

            // Output (codec) media type.
            let (subtype, profile, level) = match cfg.codec {
                core_types::VideoCodec::H264 => {
                    (MFVideoFormat_H264, 77u32 /*Main*/, 40u32 /*4.0*/)
                }
                core_types::VideoCodec::Hevc => {
                    (MFVideoFormat_HEVC, 1u32 /*Main*/, 120u32 /*4.0*/)
                }
                core_types::VideoCodec::Av1 => (MFVideoFormat_AV1, 0u32 /*Main*/, 0u32),
            };
            let out: IMFMediaType =
                MFCreateMediaType().map_err(|e| EncoderError::MF(e.to_string()))?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            out.SetGUID(&MF_MT_SUBTYPE, &subtype)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            out.SetUINT64(
                &MF_MT_FRAME_SIZE,
                pack_wh(cfg.resolution.width, cfg.resolution.height),
            )
            .map_err(|e| EncoderError::MF(e.to_string()))?;
            out.SetUINT64(&MF_MT_FRAME_RATE, pack_ratio(cfg.fps, 1))
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            out.SetUINT64(&MF_MT_AVG_BITRATE, cfg.bitrate_kbps as u64 * 1000)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, 2 /* progressive */)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, profile)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            out.SetUINT32(&MF_MT_MPEG2_LEVEL, level)
                .map_err(|e| EncoderError::MF(e.to_string()))?;

            let stream = sink
                .AddStream(&out)
                .map_err(|e| EncoderError::MF(format!("AddStream: {e}")))?;

            // Input (NV12) media type.
            let inp: IMFMediaType =
                MFCreateMediaType().map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetUINT64(
                &MF_MT_FRAME_SIZE,
                pack_wh(cfg.resolution.width, cfg.resolution.height),
            )
            .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetUINT64(&MF_MT_FRAME_RATE, pack_ratio(cfg.fps, 1))
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetUINT32(&MF_MT_INTERLACE_MODE, 2)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetUINT32(&MF_MT_DEFAULT_STRIDE, cfg.resolution.width)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetUINT32(
                &MF_MT_SAMPLE_SIZE,
                cfg.resolution.width * cfg.resolution.height * 3 / 2,
            )
            .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetUINT32(&MF_MT_FIXED_SIZE_SAMPLES, 1)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_ratio(1, 1))
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetUINT32(&MF_MT_YUV_MATRIX, 2 /* BT709 */)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetUINT32(&MF_MT_TRANSFER_FUNCTION, 2 /* BT709 */)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetUINT32(&MF_MT_VIDEO_PRIMARIES, 2 /* BT709 */)
                .map_err(|e| EncoderError::MF(e.to_string()))?;

            // Rate control: MF_MT_AVG_BITRATE alone is only a hint. AMD AMF (and
            // some other hardware encoder MFTs) default to an unconstrained /
            // peak mode that overshoots the requested average by ~2x (measured:
            // 15 Mbps requested -> 28.9 Mbps on a real clip). Pass the encoder
            // properties through the Sink Writer's encoding-parameters
            // attribute store (third argument of SetInputMediaType): CBR with
            // mean = target and max = 1.1x target, plus the GOP length so
            // keyframes land on our segment grid. Measured on worst-case noise:
            // 12 Mbps target -> 12.4-12.5 Mbps (1.03-1.04x).
            let mean_bps = cfg.bitrate_kbps.max(100).saturating_mul(1_000);
            let max_bps = ((mean_bps as u64 * 11 / 10).min(u32::MAX as u64)) as u32;
            let gop = ((cfg.fps as f32 * cfg.gop_seconds).round() as u32).clamp(1, 600);
            let params: windows::core::Result<IMFAttributes> = (|| {
                let mut opt: Option<IMFAttributes> = None;
                MFCreateAttributes(&mut opt, 4)?;
                let a = opt.expect("attributes created");
                a.SetUINT32(
                    &CODECAPI_AVEncCommonRateControlMode,
                    eAVEncCommonRateControlMode_CBR.0 as u32,
                )?;
                a.SetUINT32(&CODECAPI_AVEncCommonMeanBitRate, mean_bps)?;
                a.SetUINT32(&CODECAPI_AVEncCommonMaxBitRate, max_bps)?;
                a.SetUINT32(&CODECAPI_AVEncMPVGOPSize, gop)?;
                Ok(a)
            })();
            let set_in = match &params {
                Ok(p) => match sink.SetInputMediaType(stream, &inp, Some(p)) {
                    Ok(()) => {
                        eprintln!(
                            "encoder-mft: rate control CBR mean={mean_bps} max={max_bps} gop={gop} ({} kbps target)",
                            cfg.bitrate_kbps
                        );
                        Ok(())
                    }
                    Err(e) => {
                        eprintln!(
                            "encoder-mft: rate-control params rejected ({e}); retrying without them"
                        );
                        sink.SetInputMediaType(stream, &inp, None::<&IMFAttributes>)
                    }
                },
                Err(e) => {
                    eprintln!("encoder-mft: encoder params alloc failed ({e})");
                    sink.SetInputMediaType(stream, &inp, None::<&IMFAttributes>)
                }
            };
            set_in.map_err(|e| EncoderError::MF(format!("SetInputMediaType: {e}")))?;
            sink.BeginWriting()
                .map_err(|e| EncoderError::MF(format!("BeginWriting: {e}")))?;

            Ok(Self {
                sink,
                stream,
                nv12_len: cfg.resolution.width * cfg.resolution.height * 3 / 2,
                frames_written: 0,
            })
        }
    }

    /// Push one NV12 frame. `duration_100ns` is 10_000_000 / fps.
    pub fn write_nv12(
        &mut self,
        nv12: &[u8],
        time_100ns: i64,
        duration_100ns: i64,
    ) -> Result<(), EncoderError> {
        debug_assert_eq!(nv12.len(), self.nv12_len as usize, "NV12 length mismatch");
        unsafe {
            let sample: IMFSample =
                MFCreateSample().map_err(|e| EncoderError::MF(e.to_string()))?;
            let buffer: IMFMediaBuffer =
                MFCreateMemoryBuffer(self.nv12_len).map_err(|e| EncoderError::MF(e.to_string()))?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            buffer
                .Lock(&mut ptr, None, None)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            let n = self.nv12_len as usize;
            if nv12.len() >= n {
                std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr, n);
            } else {
                std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr, nv12.len());
                // zero the tail
                std::ptr::write_bytes(ptr.add(nv12.len()), 0, n - nv12.len());
            }
            buffer
                .SetCurrentLength(self.nv12_len)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            buffer
                .Unlock()
                .map_err(|e| EncoderError::MF(e.to_string()))?;

            sample
                .AddBuffer(&buffer)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            sample
                .SetSampleTime(time_100ns)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            sample
                .SetSampleDuration(duration_100ns)
                .map_err(|e| EncoderError::MF(e.to_string()))?;

            self.sink
                .WriteSample(self.stream, &sample)
                .map_err(|e| EncoderError::Failed(format!("WriteSample: {e}")))?;
            self.frames_written += 1;
            Ok(())
        }
    }

    pub fn frames_written(&self) -> u64 {
        self.frames_written
    }

    /// Flush + close the file. After this the MP4 is playable.
    pub fn finish(self) -> Result<u64, EncoderError> {
        unsafe {
            self.sink
                .Finalize()
                .map_err(|e| EncoderError::Failed(format!("Finalize: {e}")))?;
        }
        Ok(self.frames_written)
    }
}

/// Inclusive AAC-LC bitrate range accepted per audio track by the public API (kbps).
pub const AAC_MIN_BITRATE_KBPS: u32 = 64;
pub const AAC_MAX_BITRATE_KBPS: u32 = 320;

/// The bitrates the in-box Windows Media Foundation AAC-LC encoder accepts for
/// 48 kHz **stereo** (`SetInputMediaType` rejects everything else with
/// `0xC00D36B4`). Measured on Win10 19045: 64/72/80/88/112/144/176/208/224/240/
/// 256/288/320 are rejected; only these four open.
pub const AAC_SUPPORTED_STEREO_BITRATES_KBPS: [u32; 4] = [96, 128, 160, 192];

/// Validate a requested AAC track bitrate (64..=320 kbps); typed error otherwise.
pub fn validate_aac_bitrate(kbps: u32) -> Result<u32, EncoderError> {
    if (AAC_MIN_BITRATE_KBPS..=AAC_MAX_BITRATE_KBPS).contains(&kbps) {
        Ok(kbps)
    } else {
        Err(EncoderError::Failed(format!(
            "AAC bitrate {kbps} kbps out of range ({AAC_MIN_BITRATE_KBPS}..={AAC_MAX_BITRATE_KBPS})"
        )))
    }
}

/// Resolve a requested 64–320 kbps AAC bitrate to the nearest bitrate the in-box
/// MF AAC-LC encoder actually accepts for 48 kHz stereo (ties go to the higher
/// rate). Returns `(effective_kbps, exact)`. The encoder cannot go below 96 or
/// above 192 kbps for stereo, so `exact` is false for those requests.
pub fn nearest_supported_aac_bitrate(requested_kbps: u32) -> (u32, bool) {
    let best = AAC_SUPPORTED_STEREO_BITRATES_KBPS
        .iter()
        .copied()
        .min_by_key(|&b| (b.abs_diff(requested_kbps), std::cmp::Reverse(b)))
        .unwrap_or(128);
    (best, best == requested_kbps)
}

/// A running MF Sink Writer **AAC-LC** audio-only session, writing one `mp4a`
/// track to its own small MP4 file ("audio sidecar").
///
/// The MP4 Sink Writer handles at most one audio + one video stream per file,
/// so each audio source of a multi-track recording gets one of these per GOP
/// segment; `replay-buffer::mp4::mux_multitrack` later merges the sidecars
/// losslessly into the final multi-track MP4 (see Slice 2c).
///
/// Input is canonical 48 kHz stereo float32 (`MFAudioFormat_Float`); the Sink
/// Writer's built-in AAC encoder emits AAC-LC frames. Timestamps are derived
/// from the cumulative sample count so they stay monotonic and drift-free.
pub struct AacTrackWriter {
    sink: IMFSinkWriter,
    stream: u32,
    sample_rate: u32,
    channels: u16,
    samples_written: u64,
    /// 100 ns timestamp of the next sample (exact integer carry, no per-block rounding).
    next_time_100ns: i64,
}

impl AacTrackWriter {
    /// Open `path` and configure an AAC-LC output + float32 PCM input stream.
    /// `bitrate_kbps` must be within [`AAC_MIN_BITRATE_KBPS`, `AAC_MAX_BITRATE_KBPS`].
    pub fn new(
        path: &str,
        bitrate_kbps: u32,
        sample_rate: u32,
        channels: u16,
    ) -> Result<Self, EncoderError> {
        validate_aac_bitrate(bitrate_kbps)?;
        if sample_rate == 0 || channels == 0 {
            return Err(EncoderError::Failed("bad audio format".into()));
        }
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, 0).map_err(|e| EncoderError::MF(format!("MFStartup: {e}")))?;

            let wide = utf16z(path);
            // Audio-only sidecar: no MF_LOW_LATENCY / hardware transform attributes
            // (those are the video H.264 sink-writer invariants).
            let sink: IMFSinkWriter = MFCreateSinkWriterFromURL(
                PCWSTR(wide.as_ptr()),
                None::<&IMFByteStream>,
                None::<&IMFAttributes>,
            )
            .map_err(|e| EncoderError::MF(format!("CreateSinkWriter(audio): {e}")))?;

            // Output (AAC-LC) media type.
            let out: IMFMediaType =
                MFCreateMediaType().map_err(|e| EncoderError::MF(e.to_string()))?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels as u32)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bitrate_kbps * 1000 / 8)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            // 0x29 = AAC-LC (profile 2) with level indication 41; payload type 0 = raw AAC.
            out.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)
                .map_err(|e| EncoderError::MF(e.to_string()))?;

            let stream = sink
                .AddStream(&out)
                .map_err(|e| EncoderError::MF(format!("AddStream(audio): {e}")))?;

            // Input: canonical 48 kHz stereo float32.
            let inp: IMFMediaType =
                MFCreateMediaType().map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels as u32)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 32)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, channels as u32 * 4)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            inp.SetUINT32(
                &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
                sample_rate * channels as u32 * 4,
            )
            .map_err(|e| EncoderError::MF(e.to_string()))?;

            sink.SetInputMediaType(stream, &inp, None::<&IMFAttributes>)
                .map_err(|e| EncoderError::MF(format!("SetInputMediaType(audio): {e}")))?;
            sink.BeginWriting()
                .map_err(|e| EncoderError::MF(format!("BeginWriting(audio): {e}")))?;

            Ok(Self {
                sink,
                stream,
                sample_rate,
                channels,
                samples_written: 0,
                next_time_100ns: 0,
            })
        }
    }

    /// Push interleaved float32 PCM (`channels` samples per frame). Returns the
    /// number of audio frames written. Timestamps come from the cumulative
    /// frame count: `t = round(frames * 10_000_000 / sample_rate)` so block
    /// boundaries never accumulate rounding error.
    pub fn write_f32(&mut self, interleaved: &[f32]) -> Result<usize, EncoderError> {
        let ch = self.channels as usize;
        let frames = interleaved.len() / ch;
        if frames == 0 {
            return Ok(0);
        }
        let bytes = frames * ch * 4;
        unsafe {
            let sample: IMFSample =
                MFCreateSample().map_err(|e| EncoderError::MF(e.to_string()))?;
            let buffer: IMFMediaBuffer =
                MFCreateMemoryBuffer(bytes as u32).map_err(|e| EncoderError::MF(e.to_string()))?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            buffer
                .Lock(&mut ptr, None, None)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            std::ptr::copy_nonoverlapping(interleaved.as_ptr() as *const u8, ptr, bytes);
            buffer
                .SetCurrentLength(bytes as u32)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            buffer
                .Unlock()
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            sample
                .AddBuffer(&buffer)
                .map_err(|e| EncoderError::MF(e.to_string()))?;

            let time = self.next_time_100ns;
            let total_frames = self.samples_written + frames as u64;
            let next = ((total_frames as u128 * 10_000_000u128) / self.sample_rate as u128) as i64;
            sample
                .SetSampleTime(time)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            sample
                .SetSampleDuration(next - time)
                .map_err(|e| EncoderError::MF(e.to_string()))?;

            self.sink
                .WriteSample(self.stream, &sample)
                .map_err(|e| EncoderError::Failed(format!("WriteSample(audio): {e}")))?;
            self.samples_written = total_frames;
            self.next_time_100ns = next;
            Ok(frames)
        }
    }

    /// Audio frames fed so far.
    pub fn frames_written(&self) -> u64 {
        self.samples_written
    }

    /// Flush + close the sidecar MP4. After this the file is a playable AAC track.
    pub fn finish(self) -> Result<u64, EncoderError> {
        unsafe {
            self.sink
                .Finalize()
                .map_err(|e| EncoderError::Failed(format!("Finalize(audio): {e}")))?;
        }
        Ok(self.samples_written)
    }
}

fn pack_wh(w: u32, h: u32) -> u64 {
    ((w as u64) << 32) | (h as u64)
}

fn pack_ratio(num: u32, den: u32) -> u64 {
    ((num as u64) << 32) | (den as u64)
}

fn utf16z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aac_bitrate_validation_and_nearest_supported() {
        assert!(validate_aac_bitrate(64).is_ok());
        assert!(validate_aac_bitrate(320).is_ok());
        assert!(validate_aac_bitrate(63).is_err());
        assert!(validate_aac_bitrate(321).is_err());
        assert_eq!(nearest_supported_aac_bitrate(64), (96, false));
        assert_eq!(nearest_supported_aac_bitrate(96), (96, true));
        assert_eq!(nearest_supported_aac_bitrate(112), (128, false)); // tie -> higher
        assert_eq!(nearest_supported_aac_bitrate(128), (128, true));
        assert_eq!(nearest_supported_aac_bitrate(160), (160, true));
        assert_eq!(nearest_supported_aac_bitrate(192), (192, true));
        assert_eq!(nearest_supported_aac_bitrate(320), (192, false));
    }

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

    #[test]
    fn packing() {
        assert_eq!(pack_wh(1920, 1080), (1920u64 << 32) | 1080);
        assert_eq!(pack_ratio(60, 1), (60u64 << 32) | 1);
    }
}
