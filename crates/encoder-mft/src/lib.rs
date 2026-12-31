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

use core_types::{EncoderConfig, EncoderVendor};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFByteStream, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSinkWriter,
    MF_LOW_LATENCY, MF_MT_ALL_SAMPLES_INDEPENDENT, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE,
    MF_MT_FIXED_SIZE_SAMPLES, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MPEG2_LEVEL, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SAMPLE_SIZE, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_PRIMARIES,
    MF_MT_YUV_MATRIX, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_VERSION, MFCreateAttributes,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL,
    MFMediaType_Video, MFStartup, MFVideoFormat_H264, MFVideoFormat_NV12,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::PCWSTR;

#[derive(Debug, thiserror::Error)]
pub enum EncoderError {
    #[error("no hardware encoder found (would fall back)")]
    NoHardware,
    #[error("media foundation error: {0}")]
    MF(String),
    #[error("encode failed: {0}")]
    Failed(String),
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

            // Output (H.264) media type.
            let out: IMFMediaType =
                MFCreateMediaType().map_err(|e| EncoderError::MF(e.to_string()))?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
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
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, 77 /* Main */)
                .map_err(|e| EncoderError::MF(e.to_string()))?;
            out.SetUINT32(&MF_MT_MPEG2_LEVEL, 40 /* 4.0 */)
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

            sink.SetInputMediaType(stream, &inp, None::<&IMFAttributes>)
                .map_err(|e| EncoderError::MF(format!("SetInputMediaType: {e}")))?;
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
