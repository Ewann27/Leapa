//! Live hardware probe for the Phase-2b audio slices (process loopback + mic).
//!
//! Run:
//!   cargo run -p audio-engine --example audio_probe -- --tone
//!   cargo run -p audio-engine --example audio_probe -- --tone --exclude 4
//!   cargo run -p audio-engine --example audio_probe -- --list
//!   cargo run -p audio-engine --example audio_probe -- --mic --gain 100
//!
//! `--tone` renders a 440 Hz stereo sine from THIS process on the default
//! render endpoint and captures it through WASAPI process loopback
//! (`INCLUDE_TARGET_PROCESS_TREE` on our own PID), so the probe is
//! self-contained: no other app has to be playing anything. It prints the
//! measured RMS / peak / zero-crossing frequency and the timeline counters
//! (blocks, gap-filled frames, trimmed/dropped late frames, QPC span).

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use audio_engine::{
    AudioBlock, AudioError, LoopbackMode, MicCapture, ProAudio, ProcessLoopback,
    discover_audio_sessions,
};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, eConsole,
    eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::core::GUID;

const TONE_AMP: f32 = 0.30;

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

fn dbfs(rms: f64) -> String {
    if rms <= 1e-9 {
        "-inf".to_string()
    } else {
        format!("{:.2}", 20.0 * rms.log10())
    }
}

#[derive(Default)]
struct Meter {
    blocks: u64,
    frames: u64,
    sum_sq: f64,
    samples: u64,
    peak: f32,
    max_block_rms: f64,
    crossings: u64,
    prev_left: f32,
    first_qpc: Option<i64>,
    last_qpc: i64,
    non_monotonic: u64,
    bad_step: u64,
    nonzero_samples: u64,
}

impl Meter {
    fn push(&mut self, block: &AudioBlock) {
        self.blocks += 1;
        if self.first_qpc.is_some() {
            if block.qpc_us <= self.last_qpc {
                self.non_monotonic += 1;
            } else if block.qpc_us - self.last_qpc != 10_000 {
                self.bad_step += 1;
            }
        } else {
            self.first_qpc = Some(block.qpc_us);
        }
        self.last_qpc = block.qpc_us;

        let mut block_sq = 0f64;
        let (frames, _) = block.samples.as_chunks::<2>();
        for frame in frames {
            let l = frame[0];
            let r = frame[1];
            self.frames += 1;
            for s in [l, r] {
                let v = s as f64;
                self.sum_sq += v * v;
                self.samples += 1;
                self.peak = self.peak.max(s.abs());
                block_sq += v * v;
                if s != 0.0 {
                    self.nonzero_samples += 1;
                }
            }
            if self.prev_left <= 0.0 && l > 0.0 {
                self.crossings += 1;
            }
            self.prev_left = l;
        }
        if !block.samples.is_empty() {
            let block_rms = (block_sq / block.samples.len() as f64).sqrt();
            self.max_block_rms = self.max_block_rms.max(block_rms);
        }
    }

    fn rms(&self) -> f64 {
        if self.samples == 0 {
            0.0
        } else {
            (self.sum_sq / self.samples as f64).sqrt()
        }
    }

    fn span_us(&self) -> i64 {
        match self.first_qpc {
            Some(first) if self.blocks > 0 => self.last_qpc + 10_000 - first,
            _ => 0,
        }
    }

    fn freq_est_hz(&self) -> Option<f64> {
        let span = self.span_us();
        if span <= 0 || self.crossings == 0 {
            None
        } else {
            Some(self.crossings as f64 * 1_000_000.0 / span as f64)
        }
    }
}

// ---------------------------------------------------------------------------
// Tone renderer: plays a stereo sine from this process on the default render
// endpoint (its own thread + COM apartment) so process loopback has real audio
// to capture.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum SampleKind {
    F32,
    I16,
}

struct ToneHandle {
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl ToneHandle {
    fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn spawn_tone(freq_hz: f32) -> Result<ToneHandle, String> {
    let (tx, rx) = mpsc::channel::<Result<(), String>>();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    let join = thread::spawn(move || {
        let started = unsafe { tone_thread(freq_hz, stop_thread, &tx) };
        if let Err(e) = started {
            let _ = tx.send(Err(e));
        }
    });
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(ToneHandle {
            stop,
            join: Some(join),
        }),
        Ok(Err(e)) => Err(e),
        Err(_) => Err("tone thread timed out starting".into()),
    }
}

unsafe fn tone_thread(
    freq_hz: f32,
    stop: Arc<AtomicBool>,
    tx: &mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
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
            // WAVEFORMATEX / WAVEFORMATEXTENSIBLE are `#[repr(C, packed(1))]`:
            // copy fields to locals by value before comparing or printing.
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
            let _ = tx.send(Ok(()));

            println!(
                "tone: rendering {freq_hz} Hz sine (amp {TONE_AMP}) at {rate} Hz, {channels} ch, buffer {buf_frames} frames"
            );

            let mut phase: u64 = 0;
            while !stop.load(Ordering::SeqCst) {
                let Ok(padding) = client.GetCurrentPadding() else {
                    break;
                };
                let avail = buf_frames.saturating_sub(padding);
                if avail > 0
                    && let Ok(ptr) = render.GetBuffer(avail)
                {
                    for i in 0..avail as usize {
                        let s = TONE_AMP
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
                thread::sleep(Duration::from_millis(4));
            }
            let _ = client.Stop();
            Ok(())
        })();
        if let Err(e) = &result {
            let _ = tx.send(Err(e.clone()));
        }
        CoUninitialize();
        result
    }
}

// ---------------------------------------------------------------------------
// Probes
// ---------------------------------------------------------------------------

fn run_loopback(
    label: &str,
    target_pid: u32,
    mode: LoopbackMode,
    seconds: f32,
    expect_tone_hz: Option<f32>,
    expect_silence: bool,
) -> bool {
    let _pro = ProAudio::enter();
    let mut cap = match ProcessLoopback::new(target_pid, mode) {
        Ok(c) => c,
        Err(e) => {
            println!("{label}: OPEN FAILED: {e}");
            return false;
        }
    };
    println!(
        "{label}: process loopback activated + started (target_pid={target_pid}, mode={mode:?})"
    );

    let mut meter = Meter::default();
    let wall = Instant::now();
    while wall.elapsed() < Duration::from_secs_f32(seconds) {
        match cap.read_block_timeout(100) {
            Ok(Some(block)) => meter.push(&block),
            Ok(None) => {}
            Err(e) => {
                println!("{label}: read failed after {} blocks: {e}", meter.blocks);
                break;
            }
        }
    }
    let wall_s = wall.elapsed().as_secs_f64();
    let stats = cap.stats();
    let span_s = meter.span_us() as f64 / 1e6;

    println!(
        "{label}: blocks={} frames={} samples={} bytes={}",
        meter.blocks,
        meter.frames,
        meter.samples,
        meter.samples * 4
    );
    println!(
        "{label}: wall={wall_s:.2}s qpc_span={span_s:.2}s nonzero_samples={}",
        meter.nonzero_samples
    );
    println!(
        "{label}: rms={} dBFS peak={:.4} max_block_rms={} dBFS",
        dbfs(meter.rms()),
        meter.peak,
        dbfs(meter.max_block_rms)
    );
    println!(
        "{label}: timeline packets={} gaps_filled={} frames_filled={} frames_trimmed={} frames_dropped={} non_monotonic_qpc={} bad_qpc_step={}",
        stats.packets,
        stats.gaps_filled,
        stats.frames_filled,
        stats.frames_trimmed,
        stats.frames_dropped,
        meter.non_monotonic,
        meter.bad_step
    );

    let mut ok =
        meter.blocks > 0 && meter.non_monotonic == 0 && stats.blocks_emitted == meter.blocks;
    if let Some(f) = expect_tone_hz {
        let est = meter.freq_est_hz();
        match est {
            Some(hz) => {
                let err = (hz - f as f64).abs() / f as f64;
                println!(
                    "{label}: zero-crossing freq estimate={hz:.1} Hz (expected {f} Hz, err={:.2}%)",
                    err * 100.0
                );
                let rms_db = 20.0 * meter.rms().max(1e-12).log10();
                let tone_ok = err < 0.10 && rms_db > -40.0;
                println!(
                    "{label}: tone {}",
                    if tone_ok { "DETECTED" } else { "NOT DETECTED" }
                );
                ok &= tone_ok;
            }
            None => {
                println!("{label}: zero-crossing freq estimate=n/a (no signal)");
                ok = false;
            }
        }
    }
    if expect_silence {
        let silent = stats.packets == 0 || meter.nonzero_samples == 0;
        println!(
            "{label}: expected silence (target tree excluded): packets={} nonzero_samples={} -> {}",
            stats.packets,
            meter.nonzero_samples,
            if silent {
                "SILENT as expected"
            } else {
                "UNEXPECTED AUDIO"
            }
        );
        ok = silent;
    }
    // Timeline must stay on the QPC grid: every emitted block is 10 ms.
    let grid_ok = meter.span_us() == meter.blocks as i64 * 10_000;
    if !grid_ok {
        println!(
            "{label}: QPC GRID MISMATCH span_us={} blocks*10000={}",
            meter.span_us(),
            meter.blocks * 10_000
        );
    }
    ok &= grid_ok;
    println!("{label}: {}", if ok { "OK" } else { "FAIL" });
    ok
}

fn capture_phase(mic: &mut MicCapture, seconds: f32) -> Meter {
    let mut meter = Meter::default();
    let wall = Instant::now();
    while wall.elapsed() < Duration::from_secs_f32(seconds) {
        match mic.read_block_timeout(100) {
            Ok(Some(block)) => meter.push(&block),
            Ok(None) => {}
            Err(e) => {
                println!("MIC: read failed after {} blocks: {e}", meter.blocks);
                break;
            }
        }
    }
    meter
}

fn run_mic(seconds: f32, gain_pct: f32) -> bool {
    let _pro = ProAudio::enter();
    let mut mic = match MicCapture::open_default() {
        Ok(m) => m,
        Err(e) if e.is_exclusive_mode_blocked() => {
            println!("MIC: EXCLUSIVE_MODE_WARNING (graceful): {e}");
            println!("MIC: WARNING_MAPPED_OK");
            return true;
        }
        Err(AudioError::NoDevice) => {
            println!("MIC: no capture endpoint on this machine (NO_MIC - mic path not exercised)");
            return true;
        }
        Err(e) => {
            println!("MIC: open failed: {e}");
            return false;
        }
    };
    println!(
        "MIC: opened default capture endpoint (enabled={})",
        mic.is_enabled()
    );

    let g1_pct = gain_pct.clamp(0.0, 200.0);
    mic.set_gain_percent(g1_pct);
    let phase_len = (seconds / 2.0).max(0.5);
    let m1 = capture_phase(&mut mic, phase_len);
    println!(
        "MIC phase1: gain={}% blocks={} frames={} rms={} dBFS peak={:.4}",
        mic.gain() * 100.0,
        m1.blocks,
        m1.frames,
        dbfs(m1.rms()),
        m1.peak
    );

    // Second phase: 200 % (or 50 % if already near full gain) to show the gain stage acting.
    let g2_pct = if g1_pct < 190.0 { 200.0 } else { 50.0 };
    mic.set_gain_percent(g2_pct);
    let m2 = capture_phase(&mut mic, phase_len);
    println!(
        "MIC phase2: gain={}% blocks={} frames={} rms={} dBFS peak={:.4}",
        mic.gain() * 100.0,
        m2.blocks,
        m2.frames,
        dbfs(m2.rms()),
        m2.peak
    );
    let expected_db = 20.0 * (g2_pct / g1_pct).log10();
    if m1.rms() > 1e-5 {
        let measured_db = 20.0 * (m2.rms() / m1.rms()).log10();
        println!("MIC: gain step expected {expected_db:+.1} dB, measured {measured_db:+.1} dB");
    } else {
        println!(
            "MIC: input is silent (no mic signal) - gain delta not measurable, path still exercised"
        );
    }

    // Toggle off: must emit pure zeros on the same timeline.
    mic.set_enabled(false);
    let m3 = capture_phase(&mut mic, 0.5);
    println!(
        "MIC phase3 (toggled off): blocks={} frames={} peak={:.4} nonzero_samples={}",
        m3.blocks, m3.frames, m3.peak, m3.nonzero_samples
    );
    mic.set_enabled(true);
    let m4 = capture_phase(&mut mic, 0.3);
    println!(
        "MIC phase4 (toggled on): blocks={} frames={}",
        m4.blocks, m4.frames
    );

    let stats = mic.stats();
    println!(
        "MIC timeline: packets={} gaps_filled={} frames_filled={} frames_trimmed={} frames_dropped={}",
        stats.packets,
        stats.gaps_filled,
        stats.frames_filled,
        stats.frames_trimmed,
        stats.frames_dropped
    );
    let ok =
        m1.blocks > 0 && m2.blocks > 0 && m3.blocks > 0 && m3.nonzero_samples == 0 && m4.blocks > 0;
    println!("MIC: {}", if ok { "OK" } else { "FAIL" });
    ok
}

fn list_sessions() {
    match discover_audio_sessions() {
        Ok(apps) => {
            println!("active audio sessions: {}", apps.len());
            for a in apps {
                println!(
                    "  root_pid={:<6} proc={:<22} session_pid={:<6} sys={} name={:?}",
                    a.root_pid, a.process_name, a.pid, a.is_system_sounds, a.name
                );
            }
        }
        Err(e) => println!("discover failed: {e}"),
    }
}

fn usage() {
    println!(
        "audio_probe - live WASAPI probe for audio-engine (slice 2b)\n\
\n\
USAGE:\n\
  cargo run -p audio-engine --example audio_probe -- [OPTIONS]\n\
\n\
OPTIONS:\n\
  --tone             play a test tone from this probe process, capture it via process loopback\n\
                     (default target: INCLUDE own pid)\n\
  --freq <hz>        tone frequency (default 440)\n\
  --pid <n|self>     process loopback INCLUDE target process tree pid\n\
  --exclude <n|self> process loopback EXCLUDE target process tree pid (\"Everything Else\")\n\
  --expect-silence   with --tone: assert the target tree is excluded (no audio captured)\n\
  --seconds <s>      capture duration in seconds (default 5)\n\
  --mic              probe default microphone capture (on/off toggle + gain stage)\n\
  --gain <pct>       mic gain percent 0-200 (default 100)\n\
  --list             list active audio sessions (apps + root pids)\n\
  -h, --help         show this help"
    );
}

fn parse_pid_or_self(s: &str, flag: &str) -> u32 {
    if s.eq_ignore_ascii_case("self") {
        std::process::id()
    } else {
        s.parse()
            .unwrap_or_else(|_| panic!("{flag} expects a pid or 'self', got {s:?}"))
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut tone = false;
    let mut freq = 440.0f32;
    let mut pid: Option<u32> = None;
    let mut exclude: Option<u32> = None;
    let mut want_silence = false;
    let mut seconds = 5.0f32;
    let mut mic = false;
    let mut gain_pct = 100.0f32;
    let mut list = false;

    let mut i = 0;
    while i < args.len() {
        let take = |i: &mut usize, name: &str| -> String {
            *i += 1;
            args.get(*i)
                .cloned()
                .unwrap_or_else(|| panic!("missing value for {name}"))
        };
        match args[i].as_str() {
            "--tone" => tone = true,
            "--freq" => freq = take(&mut i, "--freq").parse().expect("--freq number"),
            "--pid" => {
                let v = take(&mut i, "--pid");
                pid = Some(parse_pid_or_self(&v, "--pid"));
            }
            "--exclude" => {
                let v = take(&mut i, "--exclude");
                exclude = Some(parse_pid_or_self(&v, "--exclude"));
            }
            "--expect-silence" => want_silence = true,
            "--seconds" => seconds = take(&mut i, "--seconds").parse().expect("--seconds number"),
            "--mic" => mic = true,
            "--gain" => gain_pct = take(&mut i, "--gain").parse().expect("--gain number"),
            "--list" => list = true,
            "-h" | "--help" => {
                usage();
                return;
            }
            other => {
                println!("unknown argument: {other}\n");
                usage();
                std::process::exit(2);
            }
        }
        i += 1;
    }

    if !tone && pid.is_none() && exclude.is_none() && !mic && !list {
        usage();
        return;
    }

    let mut all_ok = true;

    if list {
        list_sessions();
    }

    let want_loopback = tone || pid.is_some() || exclude.is_some();
    if want_loopback {
        let tone_handle = if tone {
            match spawn_tone(freq) {
                Ok(h) => Some(h),
                Err(e) => {
                    println!("tone renderer failed to start: {e}");
                    println!("PROBE_FAIL");
                    std::process::exit(1);
                }
            }
        } else {
            None
        };
        // Give the render stream a moment to prime before the loopback starts.
        if tone_handle.is_some() {
            thread::sleep(Duration::from_millis(250));
        }

        if let Some(ex) = exclude {
            let expect = (tone && !want_silence).then_some(freq);
            all_ok &= run_loopback(
                "LOOPBACK[EXCLUDE]",
                ex,
                LoopbackMode::ExcludeTargetTree,
                seconds,
                expect,
                want_silence,
            );
        }
        if let Some(p) = pid {
            let expect = (tone && !want_silence).then_some(freq);
            all_ok &= run_loopback(
                "LOOPBACK[INCLUDE]",
                p,
                LoopbackMode::IncludeTargetTree,
                seconds,
                expect,
                want_silence,
            );
        }
        if exclude.is_none() && pid.is_none() {
            // --tone with no explicit target: capture our own process tree.
            let me = std::process::id();
            all_ok &= run_loopback(
                "LOOPBACK[INCLUDE self]",
                me,
                LoopbackMode::IncludeTargetTree,
                seconds,
                (!want_silence).then_some(freq),
                want_silence,
            );
        }

        if let Some(h) = tone_handle {
            h.stop();
        }
    }

    if mic {
        all_ok &= run_mic(seconds, gain_pct);
    }

    println!("{}", if all_ok { "PROBE_OK" } else { "PROBE_FAIL" });
    if !all_ok {
        std::process::exit(1);
    }
}
