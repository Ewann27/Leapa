//! Decode every audio stream of a saved MP4 through the Windows Media Foundation
//! Source Reader and report per-stream RMS / peak / zero-crossing frequency.
//! This is independent of our own MP4 parser and proves each audio track is a
//! separately decodable stream with its own content.
//!
//! Note: each stream is decoded through its own fresh `IMFSourceReader` — after
//! one stream reaches ENDOFSTREAM a reused reader reports ENDOFSTREAM for the
//! remaining streams without reading them.
//!
//! Run:
//!   cargo run -p encoder-mft --example decode_tracks -- D:\leapa-test\clip.mp4

use windows::Win32::Media::MediaFoundation::{
    IMFMediaBuffer, IMFMediaType, IMFSourceReader, MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
    MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION, MFAudioFormat_PCM,
    MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Audio, MFMediaType_Video,
    MFStartup,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::{GUID, PCWSTR};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn guid_str(g: &GUID) -> String {
    format!(
        "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7]
    )
}

fn main() {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: decode_tracks <file.mp4>");
        std::process::exit(2);
    };
    if let Err(e) = run(&path) {
        eprintln!("decode_tracks failed: {e}");
        std::process::exit(1);
    }
}

fn run(path: &str) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let res = run_inner(path);
        CoUninitialize();
        res
    }
}

fn open_reader(path: &str) -> Result<IMFSourceReader, String> {
    let w = wide(path);
    unsafe {
        MFCreateSourceReaderFromURL(PCWSTR(w.as_ptr()), None)
            .map_err(|e| format!("MFCreateSourceReaderFromURL: {e}"))
    }
}

unsafe fn run_inner(path: &str) -> Result<(), String> {
    unsafe {
        MFStartup(MF_VERSION, 0).map_err(|e| format!("MFStartup: {e}"))?;
        let probe = open_reader(path)?;

        // Enumerate stream indices until the source reader says invalid stream.
        let mut idx = 0u32;
        let mut audio_idx = 0u32;
        let mut video_idx = 0u32;
        let mut any = false;
        loop {
            let mt: IMFMediaType = match probe.GetNativeMediaType(idx, 0) {
                Ok(m) => m,
                Err(_) => break,
            };
            any = true;
            let major = mt.GetGUID(&MF_MT_MAJOR_TYPE).map_err(|e| e.to_string())?;
            let subtype = mt.GetGUID(&MF_MT_SUBTYPE).map_err(|e| e.to_string())?;
            if major == MFMediaType_Video {
                let wh = mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                println!(
                    "stream {idx}: VIDEO subtype={} {}x{}",
                    guid_str(&subtype),
                    (wh >> 32) as u32,
                    (wh & 0xFFFF_FFFF) as u32
                );
                video_idx = idx;
            } else if major == MFMediaType_Audio {
                let ch = mt.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(0);
                let rate = mt.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).unwrap_or(0);
                let bps = mt.GetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND).unwrap_or(0);
                println!(
                    "stream {idx}: AUDIO#{audio_idx} subtype={} {} ch {} Hz {} kbps",
                    guid_str(&subtype),
                    ch,
                    rate,
                    bps * 8 / 1000
                );
                let reader = open_reader(path)?;
                decode_audio_stream(&reader, idx, audio_idx, 48_000, 2)?;
                audio_idx += 1;
            } else {
                println!("stream {idx}: OTHER major={}", guid_str(&major));
            }
            idx += 1;
            if idx > 32 {
                break;
            }
        }
        if !any {
            return Err("source reader exposed no streams".into());
        }
        println!("streams: 1 video (idx {video_idx}), {audio_idx} audio");
        Ok(())
    }
}

unsafe fn decode_audio_stream(
    reader: &IMFSourceReader,
    stream_index: u32,
    audio_number: u32,
    rate: u32,
    channels: u16,
) -> Result<(), String> {
    unsafe {
        // Select only this stream and decode to 16-bit PCM 48 kHz stereo.
        reader
            .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
            .map_err(|e| format!("SetStreamSelection(all,false): {e}"))?;
        let pcm: IMFMediaType = MFCreateMediaType().map_err(|e| e.to_string())?;
        pcm.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
            .map_err(|e| e.to_string())?;
        pcm.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)
            .map_err(|e| e.to_string())?;
        pcm.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels as u32)
            .map_err(|e| e.to_string())?;
        pcm.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)
            .map_err(|e| e.to_string())?;
        pcm.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
            .map_err(|e| e.to_string())?;
        pcm.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, channels as u32 * 2)
            .map_err(|e| e.to_string())?;
        pcm.SetUINT32(
            &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
            rate * channels as u32 * 2,
        )
        .map_err(|e| e.to_string())?;
        reader
            .SetCurrentMediaType(stream_index, None, &pcm)
            .map_err(|e| format!("SetCurrentMediaType(pcm): {e}"))?;
        reader
            .SetStreamSelection(stream_index, true)
            .map_err(|e| format!("SetStreamSelection(on): {e}"))?;

        let mut total_frames: u64 = 0;
        let mut sum_sq: f64 = 0.0;
        let mut peak: f32 = 0.0;
        let mut crossings: u64 = 0;
        let mut prev_left: f32 = 0.0;
        let mut packets: u64 = 0;
        let mut first_ts: Option<i64> = None;
        let mut last_ts: i64 = 0;

        loop {
            let mut actual_stream = 0u32;
            let mut flags = 0u32;
            let mut ts = 0i64;
            let mut sample: Option<windows::Win32::Media::MediaFoundation::IMFSample> = None;
            reader
                .ReadSample(
                    stream_index,
                    0,
                    Some(&mut actual_stream),
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                )
                .map_err(|e| format!("ReadSample: {e}"))?;
            if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                break;
            }
            if let Some(s) = sample {
                packets += 1;
                if first_ts.is_none() {
                    first_ts = Some(ts);
                }
                last_ts = ts;
                let buf: IMFMediaBuffer =
                    s.ConvertToContiguousBuffer().map_err(|e| e.to_string())?;
                let mut ptr: *mut u8 = std::ptr::null_mut();
                let mut len: u32 = 0;
                buf.Lock(&mut ptr, None, Some(&mut len))
                    .map_err(|e| format!("Lock: {e}"))?;
                let n_samples = len as usize / 2;
                let samples = std::slice::from_raw_parts(ptr as *const i16, n_samples);
                for frame in samples.chunks_exact(channels as usize) {
                    let l = frame[0] as f32 / 32768.0;
                    total_frames += 1;
                    for &v in frame {
                        let x = v as f32 / 32768.0;
                        sum_sq += (x as f64) * (x as f64);
                        peak = peak.max(x.abs());
                    }
                    if prev_left <= 0.0 && l > 0.0 {
                        crossings += 1;
                    }
                    prev_left = l;
                }
                let _ = buf.Unlock();
            }
        }

        let rms = if total_frames == 0 {
            0.0
        } else {
            (sum_sq / (total_frames as f64 * channels as f64)).sqrt()
        };
        let secs = total_frames as f64 / rate as f64;
        let freq = if secs > 0.0 {
            crossings as f64 / secs
        } else {
            0.0
        };
        let db = if rms <= 1e-9 {
            "-inf".to_string()
        } else {
            format!("{:.2}", 20.0 * rms.log10())
        };
        println!(
            "  -> AUDIO#{audio_number} decoded PCM: frames={total_frames} ({secs:.3}s) packets={packets} ts={}..{} rms={db} dBFS peak={peak:.4} zero_crossing_freq={freq:.1} Hz",
            first_ts.unwrap_or(0),
            last_ts
        );
        Ok(())
    }
}
