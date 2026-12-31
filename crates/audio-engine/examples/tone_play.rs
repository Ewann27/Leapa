//! Play a pure stereo sine from THIS process on the default render endpoint.
//! Used as an independent audio source for process-loopback multi-track tests
//! (each invocation is its own process tree / PID).
//!
//! Run:
//!   cargo run -p audio-engine --example tone_play -- --freq 660 --seconds 30
//!   cargo run -p audio-engine --example tone_play -- --freq 440 --seconds 30 --amp 0.3

use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, eConsole,
    eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::core::GUID;

fn clsid_mm_device_enumerator() -> GUID {
    GUID::from_values(
        0xBCDE0395,
        0xE52F,
        0x467C,
        [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
    )
}

fn ks_subtype(base: u32) -> GUID {
    GUID::from_values(
        base,
        0x0000,
        0x0010,
        [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
    )
}

#[derive(Clone, Copy)]
enum SampleKind {
    F32,
    I16,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut freq = 440.0f32;
    let mut seconds = 10.0f32;
    let mut amp = 0.3f32;
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let value = args.get(i + 1).cloned().unwrap_or_default();
        match flag {
            "--freq" => {
                freq = value.parse().unwrap_or(440.0);
                i += 1;
            }
            "--seconds" => {
                seconds = value.parse().unwrap_or(10.0);
                i += 1;
            }
            "--amp" => {
                amp = value.parse().unwrap_or(0.3);
                i += 1;
            }
            "-h" | "--help" => {
                println!("usage: tone_play [--freq hz] [--seconds s] [--amp 0..1]");
                return;
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let played = unsafe { play(freq, seconds, amp) };
    if let Err(e) = played {
        eprintln!("tone_play failed: {e}");
        std::process::exit(1);
    }
}

unsafe fn play(freq_hz: f32, seconds: f32, amp: f32) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let result = (|| -> Result<(), String> {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&clsid_mm_device_enumerator(), None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("CoCreateInstance(enumerator): {e}"))?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|e| format!("GetDefaultAudioEndpoint(render): {e}"))?;
            let client: IAudioClient = device
                .Activate(CLSCTX_INPROC_SERVER, None)
                .map_err(|e| format!("Activate(IAudioClient): {e}"))?;
            let fmt_ptr = client
                .GetMixFormat()
                .map_err(|e| format!("GetMixFormat: {e}"))?;
            let base = std::ptr::read(fmt_ptr);
            let base_tag = base.wFormatTag;
            let base_bits = base.wBitsPerSample;
            let base_rate = base.nSamplesPerSec;
            let base_channels = base.nChannels;
            let (rate, channels, kind) = if base_tag == 3 && base_bits == 32 {
                (base_rate, base_channels, SampleKind::F32)
            } else if base_tag == 1 && base_bits == 16 {
                (base_rate, base_channels, SampleKind::I16)
            } else if base_tag == 0xFFFE {
                let ext = std::ptr::read(
                    fmt_ptr as *const windows::Win32::Media::Audio::WAVEFORMATEXTENSIBLE,
                );
                let bits = ext.Format.wBitsPerSample;
                let ext_rate = ext.Format.nSamplesPerSec;
                let ext_channels = ext.Format.nChannels;
                let sub = ext.SubFormat;
                if sub == ks_subtype(3) && bits == 32 {
                    (ext_rate, ext_channels, SampleKind::F32)
                } else if sub == ks_subtype(1) && bits == 16 {
                    (ext_rate, ext_channels, SampleKind::I16)
                } else {
                    return Err(format!(
                        "unsupported mix format: extensible subformat {sub:?} bits={bits}"
                    ));
                }
            } else {
                return Err(format!(
                    "unsupported mix format: tag=0x{base_tag:04X} bits={base_bits}"
                ));
            };

            let init = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                0,
                1_000_000, // 100 ms shared buffer
                0,
                fmt_ptr,
                None,
            );
            CoTaskMemFree(Some(fmt_ptr as *const c_void));
            init.map_err(|e| format!("Initialize(render): {e}"))?;

            let render: IAudioRenderClient = client
                .GetService()
                .map_err(|e| format!("GetService(IAudioRenderClient): {e}"))?;
            let buf_frames = client
                .GetBufferSize()
                .map_err(|e| format!("GetBufferSize: {e}"))?;
            client.Start().map_err(|e| format!("Start: {e}"))?;

            println!(
                "TONE_PLAYING freq={freq_hz} amp={amp} pid={} rate={rate} channels={channels} seconds={seconds}",
                std::process::id()
            );

            let mut phase: u64 = 0;
            let t0 = Instant::now();
            while t0.elapsed() < Duration::from_secs_f32(seconds) {
                let Ok(padding) = client.GetCurrentPadding() else {
                    break;
                };
                let avail = buf_frames.saturating_sub(padding);
                if avail > 0
                    && let Ok(ptr) = render.GetBuffer(avail)
                {
                    for i in 0..avail as usize {
                        let s = amp
                            * (std::f64::consts::TAU * freq_hz as f64 * phase as f64 / rate as f64)
                                .sin() as f32;
                        phase += 1;
                        for c in 0..channels as usize {
                            let idx = i * channels as usize + c;
                            match kind {
                                SampleKind::F32 => {
                                    *(ptr as *mut f32).add(idx) = s;
                                }
                                SampleKind::I16 => {
                                    *(ptr as *mut i16).add(idx) =
                                        (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                                }
                            }
                        }
                    }
                    let _ = render.ReleaseBuffer(avail, 0);
                }
                std::thread::sleep(Duration::from_millis(4));
            }
            let _ = client.Stop();
            Ok(())
        })();
        CoUninitialize();
        result
    }
}
