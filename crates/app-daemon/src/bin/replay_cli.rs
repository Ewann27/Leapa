//! `replay_cli` - end-to-end **instant-replay** smoke binary.
//!
//! Wires the full pipeline on real hardware with zero DLL injection:
//!
//! ```text
//! os-win (monitor + owning-GPU LUID)
//!   -> capture-engine  (DXGI Desktop Duplication, bound to the LUID)
//!   -> encoder-mft     (MF Sink Writer H.264, MF_LOW_LATENCY - hardware AMF/NVENC/QSV)
//!   -> audio-engine    (WASAPI process loopback per app + mic, canonical 48 kHz stereo float32)
//!   -> encoder-mft     (per-track AAC-LC sidecar per GOP segment, 48 kHz stereo)
//!   -> replay-buffer   (GOP-aligned rolling MP4 segment ring: RAM / Disk / Hybrid)
//!   -> RegisterHotKey  (Ctrl+Alt+S by default) -> lossless stitch -> playable .mp4
//! ```
//!
//! With audio flags the exported MP4 has separate AAC-LC audio tracks: video is
//! track 1, then one `mp4a` track per selected audio source (INCLUDE app trees
//! first, optional "Everything Else" EXCLUDE track, microphone last). See
//! `docs/AUDIO_PIPELINE.md` and `AGENTS.md` - `MF_LOW_LATENCY` is a hard invariant
//! baked into `encoder-mft`; do not remove it.
//!
//! Run a live 30 s test on your machine:
//! ```text
//! cargo run -p app-daemon --bin replay_cli --release -- \
//!   --monitor 0 --seconds 30 --fps 30 --bitrate 8000 \
//!   --mode ram --hotkey "ctrl+alt+s" --out D:\leapa-test
//! ```

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use audio_engine::{
    AudioBlock, AudioError, LoopbackMode, MicCapture, ProAudio, ProcessLoopback,
    discover_audio_sessions,
};
use capture_engine::{AdapterLuidArg, DxgiDuplication, resolution_preset, to_nv12};
use core_types::{BufferMode, EncoderConfig, Resolution, VideoCodec};
use encoder_mft::{
    AAC_MAX_BITRATE_KBPS, AAC_MIN_BITRATE_KBPS, AacTrackWriter, H264SinkWriter,
    nearest_supported_aac_bitrate,
};
use os_win::{GpuVendor, enumerate_monitors};
use replay_buffer::{BufferConfig, ReplayRing};

use windows::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, SetConsoleCtrlHandler,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW, WM_HOTKEY};
use windows::core::BOOL;

/// Set to `false` by the console Ctrl+C handler to request a clean shutdown.
static RUNNING: AtomicBool = AtomicBool::new(true);

/// `SetConsoleCtrlHandler` callback: mark shutdown on Ctrl+C / close / break.
unsafe extern "system" fn console_ctrl_handler(ctrl: u32) -> BOOL {
    if ctrl == CTRL_C_EVENT || ctrl == CTRL_BREAK_EVENT || ctrl == CTRL_CLOSE_EVENT {
        RUNNING.store(false, Ordering::SeqCst);
        BOOL(1) // handled
    } else {
        BOOL(0)
    }
}

/// Current process working set in MiB (for the live RAM readout).
fn working_set_mb() -> usize {
    unsafe {
        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb).is_ok() {
            counters.WorkingSetSize / (1024 * 1024)
        } else {
            0
        }
    }
}

/// Drain the thread message queue; a `WM_HOTKEY` sets `save_requested`.
fn pump_messages(save_requested: &mut bool) {
    let mut msg = MSG::default();
    // SAFETY: standard Win32 message pump; `msg` is a valid out-param.
    while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
        if msg.message == WM_HOTKEY {
            *save_requested = true;
        }
    }
}

/// How audio tracks are chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AudioSelection {
    /// No audio tracks (default, video-only recording).
    Off,
    /// Auto-discover active audio sessions (`discover_audio_sessions`): one
    /// INCLUDE track per distinct root PID; the foreground game's session (if
    /// `GameDetector` finds one) becomes audio track 0, else the first session.
    Auto,
    /// Explicit INCLUDE tracks, in the given order.
    Pids(Vec<u32>),
}

/// One planned audio source -> one audio track in the exported MP4.
#[derive(Debug, Clone)]
enum AudioSpec {
    Include { pid: u32, label: String },
    Exclude { pid: u32, label: String },
    Mic { gain_pct: f32 },
}

impl AudioSpec {
    fn describe(&self) -> String {
        match self {
            AudioSpec::Include { pid, label } => {
                format!("INCLUDE process tree pid {pid} ({label})")
            }
            AudioSpec::Exclude { pid, label } => {
                format!("EXCLUDE process tree pid {pid} ({label})")
            }
            AudioSpec::Mic { gain_pct } => {
                format!("MICROPHONE gain {gain_pct:.0}% (soft limiter on)")
            }
        }
    }
}

#[derive(Debug, Clone)]
struct Args {
    monitor: usize,
    seconds: u32,
    fps: u32,
    bitrate_kbps: u32,
    mode: BufferMode,
    gop_seconds: f32,
    hotkey: String,
    out: PathBuf,
    capture_cursor: bool,
    res: Option<Resolution>,
    codec: VideoCodec,
    bitrate2: Option<u32>,
    switch_after: Option<u32>,
    audio: AudioSelection,
    audio_exclude: Option<u32>,
    mic: bool,
    mic_gain_pct: f32,
    audio_bitrate_kbps: u32,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            monitor: 0,
            seconds: 30,
            fps: 30,
            bitrate_kbps: 8_000,
            mode: BufferMode::Ram,
            gop_seconds: 2.0,
            hotkey: "ctrl+alt+s".into(),
            out: PathBuf::from("."),
            capture_cursor: true,
            res: None,
            codec: VideoCodec::H264,
            bitrate2: None,
            switch_after: None,
            audio: AudioSelection::Off,
            audio_exclude: None,
            mic: false,
            mic_gain_pct: 100.0,
            audio_bitrate_kbps: 192,
        }
    }
}

fn parse_on_off(v: &str, flag: &str) -> Result<bool, String> {
    match v.to_ascii_lowercase().as_str() {
        "on" | "true" | "1" => Ok(true),
        "off" | "false" | "0" => Ok(false),
        other => Err(format!("{flag} expects on|off, got '{other}'")),
    }
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args::default();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    let next = |i: &mut usize| -> Result<String, String> {
        *i += 1;
        argv.get(*i)
            .cloned()
            .ok_or_else(|| "missing value".to_string())
    };
    while i < argv.len() {
        match argv[i].as_str() {
            "--monitor" => a.monitor = next(&mut i)?.parse().map_err(|_| "bad --monitor")?,
            "--seconds" => a.seconds = next(&mut i)?.parse().map_err(|_| "bad --seconds")?,
            "--fps" => a.fps = next(&mut i)?.parse().map_err(|_| "bad --fps")?,
            "--bitrate" => a.bitrate_kbps = next(&mut i)?.parse().map_err(|_| "bad --bitrate")?,
            "--gop" => a.gop_seconds = next(&mut i)?.parse().map_err(|_| "bad --gop")?,
            "--hotkey" => a.hotkey = next(&mut i)?,
            "--out" => a.out = PathBuf::from(next(&mut i)?),
            "--no-cursor" => a.capture_cursor = false,
            "--codec" => {
                a.codec = match next(&mut i)?.to_ascii_lowercase().as_str() {
                    "h264" | "avc" => VideoCodec::H264,
                    "hevc" | "h265" => VideoCodec::Hevc,
                    "av1" => VideoCodec::Av1,
                    other => return Err(format!("bad --codec '{other}'")),
                }
            }
            "--bitrate2" => a.bitrate2 = Some(next(&mut i)?.parse().map_err(|_| "bad --bitrate2")?),
            "--switch-after" => {
                a.switch_after = Some(next(&mut i)?.parse().map_err(|_| "bad --switch-after")?)
            }
            "--res" => {
                let v = next(&mut i)?;
                match v.to_ascii_lowercase().as_str() {
                    "native" | "source" | "" => a.res = None,
                    other => {
                        a.res = Some(
                            resolution_preset(other)
                                .ok_or_else(|| format!("bad --res '{other}'"))?,
                        )
                    }
                }
            }
            "--mode" => {
                a.mode = match next(&mut i)?.to_ascii_lowercase().as_str() {
                    "ram" => BufferMode::Ram,
                    "disk" => BufferMode::Disk,
                    "hybrid" => BufferMode::Hybrid,
                    other => return Err(format!("bad --mode '{other}'")),
                }
            }
            "--audio" => {
                let v = next(&mut i)?;
                a.audio = match v.to_ascii_lowercase().as_str() {
                    "off" | "none" => AudioSelection::Off,
                    "auto" => AudioSelection::Auto,
                    other => return Err(format!("bad --audio '{other}' (auto|off)")),
                }
            }
            "--audio-pid" => {
                let v = next(&mut i)?;
                let mut pids = Vec::new();
                for part in v.split(',').filter(|s| !s.trim().is_empty()) {
                    let pid: u32 = part
                        .trim()
                        .parse()
                        .map_err(|_| format!("bad --audio-pid '{part}'"))?;
                    if pid == 0 {
                        return Err("--audio-pid cannot be 0 (system sounds)".into());
                    }
                    pids.push(pid);
                }
                if pids.is_empty() {
                    return Err("--audio-pid needs at least one pid".into());
                }
                a.audio = AudioSelection::Pids(pids);
            }
            "--audio-exclude" => {
                let pid: u32 = next(&mut i)?.parse().map_err(|_| "bad --audio-exclude")?;
                if pid == 0 {
                    return Err("--audio-exclude cannot be 0".into());
                }
                a.audio_exclude = Some(pid);
            }
            "--mic" => {
                let v = next(&mut i)?;
                a.mic = parse_on_off(&v, "--mic")?;
            }
            "--mic-gain" => a.mic_gain_pct = next(&mut i)?.parse().map_err(|_| "bad --mic-gain")?,
            "--audio-bitrate" => {
                a.audio_bitrate_kbps = next(&mut i)?.parse().map_err(|_| "bad --audio-bitrate")?
            }
            "-h" | "--help" => {
                print_usage();
                std::process::exit(0);
            }
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }
    // Validation per spec: 10s..=600s rolling window.
    if !(10..=600).contains(&a.seconds) {
        return Err("--seconds must be between 10 and 600".into());
    }
    if !(1..=240).contains(&a.fps) {
        return Err("--fps must be between 1 and 240".into());
    }
    if !(1_000..=80_000).contains(&a.bitrate_kbps) {
        return Err("--bitrate (kbps) must be between 1000 and 80000".into());
    }
    if a.gop_seconds <= 0.0 || a.gop_seconds > 10.0 {
        return Err("--gop must be in (0, 10] seconds".into());
    }
    if !(AAC_MIN_BITRATE_KBPS..=AAC_MAX_BITRATE_KBPS).contains(&a.audio_bitrate_kbps) {
        return Err(format!(
            "--audio-bitrate must be between {AAC_MIN_BITRATE_KBPS} and {AAC_MAX_BITRATE_KBPS} kbps"
        ));
    }
    if !(0.0..=200.0).contains(&a.mic_gain_pct) {
        return Err("--mic-gain must be between 0 and 200 (%)".into());
    }
    Ok(a)
}

fn print_usage() {
    println!(
        "leapa replay_cli - instant-replay smoke binary\n\
         \n\
         USAGE: replay_cli [FLAGS]\n\
         \x20 --monitor <n>         monitor index (default 0)\n\
         \x20 --seconds <n>         rolling window 10..600 (default 30)\n\
         \x20 --fps <n>             capture/encode fps 1..240 (default 30)\n\
         \x20 --res <preset>        480p|720p|1080p|1440p|4k|native (default native)\n\
         \x20 --codec <c>           h264|hevc|av1 (default h264; falls back if unsupported)\n\
         \x20 --bitrate2 <k>        switch to this bitrate after --switch-after seconds\n\
         \x20 --switch-after <s>    seconds before switching to --bitrate2\n\
         \x20 --bitrate <kbps>      target bitrate 1000..80000 (default 8000)\n\
         \x20 --mode <m>            ram | disk | hybrid (default ram)\n\
         \x20 --gop <sec>           segment / keyframe seconds (default 2.0)\n\
         \x20 --hotkey <combo>      save hotkey (default \"ctrl+alt+s\")\n\
         \x20 --out <dir>           output directory (default .)\n\
         \x20 --no-cursor           do not composite the hardware mouse cursor\n\
         \x20 --audio <auto|off>    auto-discover active audio sessions as INCLUDE tracks (default off)\n\
         \x20 --audio-pid <p[,p..]> explicit INCLUDE root PIDs, in final audio-track order\n\
         \x20 --audio-exclude <pid> add an \"Everything Else\" track: EXCLUDE that process tree\n\
         \x20 --mic <on|off>        add the microphone as the LAST audio track (default off)\n\
         \x20 --mic-gain <pct>      microphone gain 0..200 % (default 100)\n\
         \x20 --audio-bitrate <k>   AAC-LC bitrate per track 64..320 kbps (default 192)\n"
    );
}

fn encoder_vendor_label(v: GpuVendor) -> &'static str {
    match v {
        GpuVendor::Nvidia => "NVENC",
        GpuVendor::Amd => "AMF",
        GpuVendor::Intel => "QSV",
        GpuVendor::Software => "MF-Software",
        GpuVendor::Other(_) => "MF-Unknown",
    }
}

fn timestamp_name() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("leapa_replay_{secs}.mp4")
}

// ---------------------------------------------------------------------------
// Audio track planning + capture threads
// ---------------------------------------------------------------------------

/// Resolve the planned audio tracks. Order = final MP4 audio track order:
/// INCLUDE tracks (active game first when detected, or explicit `--audio-pid`
/// order), then optional EXCLUDE "Everything Else" track, then the microphone.
fn build_audio_plan(args: &Args, monitors: &[os_win::MonitorInfo]) -> Vec<AudioSpec> {
    let mut plan: Vec<AudioSpec> = Vec::new();
    match &args.audio {
        AudioSelection::Off => {}
        AudioSelection::Pids(pids) => {
            for pid in pids {
                plan.push(AudioSpec::Include {
                    pid: *pid,
                    label: format!("pid:{pid}"),
                });
            }
        }
        AudioSelection::Auto => {
            let sessions = discover_audio_sessions().unwrap_or_default();
            let mut roots: Vec<(u32, String)> = Vec::new();
            for s in &sessions {
                if s.root_pid == 0 {
                    continue; // system sounds are not an app tree
                }
                if !roots.iter().any(|(p, _)| *p == s.root_pid) {
                    roots.push((s.root_pid, s.process_name.clone()));
                }
            }
            let fg = os_win::GameDetector::new().detect(monitors).ok().flatten();
            if let Some(g) = &fg
                && let Some(pos) = roots
                    .iter()
                    .position(|(_, name)| name.eq_ignore_ascii_case(&g.process_name))
            {
                let hit = roots.remove(pos);
                roots.insert(0, hit);
            }
            if roots.is_empty() {
                println!(
                    "audio: --audio auto found no active app audio sessions (only system sounds / none)"
                );
            }
            for (pid, name) in roots {
                plan.push(AudioSpec::Include { pid, label: name });
            }
        }
    }
    if let Some(pid) = args.audio_exclude {
        plan.push(AudioSpec::Exclude {
            pid,
            label: format!("everything-else(except pid {pid})"),
        });
    }
    if args.mic {
        plan.push(AudioSpec::Mic {
            gain_pct: args.mic_gain_pct,
        });
    }
    plan
}

/// Concrete capture source owned by a track reader thread. Uses the 100 ms
/// timeout pull so the thread stays responsive to the stop flag even when the
/// captured process is silent (loopback emits nothing then).
enum TrackSource {
    Loop(ProcessLoopback),
    Mic(MicCapture),
}

impl TrackSource {
    fn read_block_timeout(&mut self, ms: u32) -> Result<Option<AudioBlock>, AudioError> {
        match self {
            TrackSource::Loop(p) => p.read_block_timeout(ms),
            TrackSource::Mic(m) => m.read_block_timeout(ms),
        }
    }
}

/// A running audio track: reader thread -> channel -> `pending` FIFO (interleaved
/// stereo float32) that each segment drains for its AAC writer.
struct TrackRuntime {
    rx: Receiver<Vec<f32>>,
    pending: Vec<f32>,
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl TrackRuntime {
    fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        // Keep whatever arrived before the thread exited.
        self.drain();
    }
    fn drain(&mut self) {
        while let Ok(samples) = self.rx.try_recv() {
            self.pending.extend_from_slice(&samples);
        }
    }
}

/// Open the capture source on its own reader thread (so COM init/teardown stay
/// on that thread), wait until it reports ready, and return the runtime handle.
fn spawn_track(spec: &AudioSpec) -> Result<TrackRuntime, String> {
    let (ready_tx, ready_rx) = channel::<Result<(), String>>();
    let (blk_tx, blk_rx) = channel::<Vec<f32>>();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    let spec_owned = spec.clone();
    let join = std::thread::spawn(move || {
        let _pro = ProAudio::enter(); // MMCSS "Pro Audio" on the capture thread
        let opened: Result<TrackSource, AudioError> = match spec_owned {
            AudioSpec::Include { pid, .. } => {
                ProcessLoopback::new(pid, LoopbackMode::IncludeTargetTree).map(TrackSource::Loop)
            }
            AudioSpec::Exclude { pid, .. } => {
                ProcessLoopback::new(pid, LoopbackMode::ExcludeTargetTree).map(TrackSource::Loop)
            }
            AudioSpec::Mic { gain_pct } => MicCapture::open_default().map(|mut m| {
                m.set_gain_percent(gain_pct);
                TrackSource::Mic(m)
            }),
        };
        let mut source = match opened {
            Ok(s) => {
                let _ = ready_tx.send(Ok(()));
                s
            }
            Err(e) => {
                let _ = ready_tx.send(Err(e.to_string()));
                return;
            }
        };
        while !stop_thread.load(Ordering::SeqCst) {
            match source.read_block_timeout(100) {
                Ok(Some(block)) => {
                    if blk_tx.send(block.samples).is_err() {
                        break;
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    eprintln!("  audio track read error: {e}");
                    break;
                }
            }
        }
    });
    match ready_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(())) => Ok(TrackRuntime {
            rx: blk_rx,
            pending: Vec::new(),
            stop,
            join: Some(join),
        }),
        Ok(Err(e)) => {
            let _ = join.join();
            Err(e)
        }
        Err(_) => {
            stop.store(true, Ordering::SeqCst);
            let _ = join.join();
            Err("audio track open timed out".into())
        }
    }
}

fn drain_audio_tracks(tracks: &mut [TrackRuntime]) {
    for t in tracks.iter_mut() {
        t.drain();
    }
}

/// Cumulative AAC-LC frames (1024 samples each @ 48 kHz) that should have been
/// encoded after `video_frames_total` video frames at `fps`: `round(frames *
/// 48000 / (fps * 1024))`. Keeps the audio timeline locked to the video timeline
/// with at most half an AAC frame of error and zero drift across segments.
fn aac_frames_for_video(video_frames_total: u64, fps: u32) -> u64 {
    let num = video_frames_total as u128 * 48_000;
    let den = fps as u128 * 1024;
    ((num + den / 2) / den) as u64
}

fn open_audio_writers(
    segtmp: &Path,
    seg_index: u64,
    n_tracks: usize,
    bitrate_kbps: u32,
) -> Result<Vec<AacTrackWriter>, Box<dyn std::error::Error>> {
    let mut writers = Vec::with_capacity(n_tracks);
    for k in 0..n_tracks {
        let path = segtmp.join(format!("seg_{seg_index}_a{k}.mp4"));
        writers.push(AacTrackWriter::new(
            path.to_str().ok_or("non-unicode segment path")?,
            bitrate_kbps,
            48_000,
            2,
        )?);
    }
    Ok(writers)
}

/// Feed each track's AAC writer so its cumulative sample count reaches the
/// video-derived target, finish the sidecar MP4, and return the sidecar bytes in
/// track order. Missing samples are zero-filled; surplus stays in `pending` for
/// the next segment so A/V stays aligned without dropping late audio.
fn flush_segment_audio(
    writers: Vec<AacTrackWriter>,
    tracks: &mut [TrackRuntime],
    audio_fed: &mut [u64],
    segtmp: &Path,
    seg_index: u64,
    video_frames_total: u64,
    fps: u32,
) -> Result<Vec<Vec<u8>>, Box<dyn std::error::Error>> {
    drain_audio_tracks(tracks);
    let target_samples = aac_frames_for_video(video_frames_total, fps) as usize * 1024;
    let mut sidecars = Vec::with_capacity(writers.len());
    for (k, mut w) in writers.into_iter().enumerate() {
        // `audio_fed[k]` is the CUMULATIVE samples already encoded for this track
        // across all previous segments; each segment gets only the delta up to
        // the video-derived target.
        let mut need = target_samples.saturating_sub(audio_fed[k] as usize);
        if need == 0 {
            // Never finalize an AAC sink that received nothing; the extra frame
            // re-anchors on the next segment because `audio_fed` tracks reality.
            need = 1024;
        }
        let to_write = need;
        {
            let pending = &mut tracks[k].pending;
            while need > 0 {
                let avail = pending.len() / 2;
                if avail == 0 {
                    break;
                }
                let take = avail.min(need);
                let mut off = 0usize;
                while off < take {
                    let n = (take - off).min(480);
                    w.write_f32(&pending[off * 2..(off + n) * 2])?;
                    off += n;
                }
                pending.drain(..take * 2);
                need -= take;
            }
        }
        if need > 0 {
            // Audio did not arrive in time for this segment's tail: pad silence.
            let zeros = vec![0.0f32; 480 * 2];
            while need > 0 {
                let n = need.min(480);
                w.write_f32(&zeros[..n * 2])?;
                need -= n;
            }
        }
        debug_assert_eq!(w.frames_written(), to_write as u64);
        audio_fed[k] += to_write as u64;
        let path = segtmp.join(format!("seg_{seg_index}_a{k}.mp4"));
        w.finish()?;
        let bytes = std::fs::read(&path)?;
        let _ = std::fs::remove_file(&path);
        sidecars.push(bytes);
    }
    Ok(sidecars)
}

/// Throw away audio writers for a segment that recorded zero video frames
/// (never finalize an empty sink - see AGENTS.md empty-segment guard).
fn discard_audio_writers(writers: Vec<AacTrackWriter>, segtmp: &Path, seg_index: u64) {
    let n = writers.len();
    drop(writers);
    for k in 0..n {
        let _ = std::fs::remove_file(segtmp.join(format!("seg_{seg_index}_a{k}.mp4")));
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}\n");
            print_usage();
            std::process::exit(2);
        }
    };

    // --- OS + monitor selection ------------------------------------------------
    let os = os_win::WindowsInfo::detect()?;
    let monitors = enumerate_monitors()?;
    let m = monitors
        .get(args.monitor)
        .ok_or_else(|| format!("no monitor index {}", args.monitor))?;
    std::fs::create_dir_all(&args.out)?;
    let segtmp = args.out.join(".leapa-seg");
    std::fs::create_dir_all(&segtmp)?;

    println!("=== leapa replay_cli ===");
    println!(
        "OS: build {} (win11={}) -> capture backend DXGI (default for this build)",
        os.build, os.is_win11
    );
    println!(
        "monitor {}: {}x{} @{}Hz  vendor={:?}  luid=({:#x},{:#x})  output_index={}",
        args.monitor,
        m.width(),
        m.height(),
        m.refresh_hz,
        m.vendor,
        m.owning_adapter.high,
        m.owning_adapter.low,
        m.output_index
    );
    let target_res = args.res.unwrap_or(Resolution {
        width: m.width(),
        height: m.height(),
    });
    let res_label = match args.res {
        Some(_) => format!("{}x{} (preset)", target_res.width, target_res.height),
        None => "native".to_string(),
    };
    let caps = encoder_mft::detect_encoder_caps();
    println!(
        "codec caps (hardware): H.264={} HEVC={} AV1={}",
        caps.h264, caps.hevc, caps.av1
    );
    // Resolve codec with a clean typed fallback if the adapter lacks it.
    let codec = if caps.supports(args.codec) {
        args.codec
    } else {
        println!(
            "  codec {:?} not supported by this adapter -> falling back to H.264",
            args.codec
        );
        VideoCodec::H264
    };
    println!(
        "encoder: {} via MF Sink Writer ({:?}, MF_LOW_LATENCY)  |  mode={:?}  window={}s  fps={}  bitrate={}kbps  res={}",
        encoder_vendor_label(m.vendor),
        codec,
        args.mode,
        args.seconds,
        args.fps,
        args.bitrate_kbps,
        res_label
    );

    // --- audio track plan + capture threads ------------------------------------
    let plan = build_audio_plan(&args, &monitors);
    let (eff_audio_kbps, exact_audio_kbps) = nearest_supported_aac_bitrate(args.audio_bitrate_kbps);
    if !plan.is_empty() {
        println!(
            "audio: AAC-LC 48 kHz stereo, {} kbps effective per track (requested {} kbps{}; in-box MF AAC encoder supports 96/128/160/192 for stereo)",
            eff_audio_kbps,
            args.audio_bitrate_kbps,
            if exact_audio_kbps {
                ""
            } else {
                " -> mapped to nearest supported"
            }
        );
        if args.audio == AudioSelection::Auto {
            println!(
                "  (--audio auto: one INCLUDE track per active session's root PID; foreground game first when detected)"
            );
        }
    }
    let mut tracks: Vec<TrackRuntime> = Vec::new();
    for spec in &plan {
        let idx = tracks.len();
        match spawn_track(spec) {
            Ok(rt) => {
                println!("  audio track {idx}: {} -> capturing", spec.describe());
                tracks.push(rt);
            }
            Err(e)
                if matches!(spec, AudioSpec::Mic { .. })
                    && e.to_lowercase().contains("exclusive mode") =>
            {
                println!(
                    "  audio track {idx}: {} -> SKIPPED (EXCLUSIVE_MODE_WARNING: {e})",
                    spec.describe()
                );
            }
            Err(e) => {
                println!("  audio track {idx}: {} -> SKIPPED ({e})", spec.describe());
            }
        }
    }
    let n_audio_tracks = tracks.len();
    if n_audio_tracks > 0 {
        println!(
            "  audio layout: video = track 1, then {n_audio_tracks} AAC track(s) in the order above"
        );
    }

    // --- capture bound to the monitor's owning GPU adapter ---------------------
    let mut dup = DxgiDuplication::new(
        AdapterLuidArg {
            high: m.owning_adapter.high,
            low: m.owning_adapter.low,
        },
        m.output_index,
    )?;
    dup.set_capture_cursor(args.capture_cursor);
    println!(
        "cursor: {}",
        if args.capture_cursor {
            "compositing hardware cursor (DXGI pointer shape)"
        } else {
            "disabled (--no-cursor)"
        }
    );
    let mut cfg = EncoderConfig {
        codec,
        fps: args.fps,
        bitrate_kbps: args.bitrate_kbps,
        gop_seconds: args.gop_seconds,
        resolution: target_res,
        ..EncoderConfig::default()
    };

    // --- ring buffer -----------------------------------------------------------
    let headroom_bytes = (args.bitrate_kbps as usize * 1000 / 8) * args.seconds as usize * 2;
    let ring_cfg = BufferConfig {
        mode: args.mode,
        window_seconds: args.seconds,
        max_bytes: headroom_bytes.max(64 * 1024 * 1024),
        hybrid_ram_cap_bytes: (256 * 1024 * 1024).max(headroom_bytes / 2),
        disk_dir: segtmp.clone(),
    };
    let mut ring = ReplayRing::new(ring_cfg);
    ring.set_clock(0);

    // --- hotkey (thread registration -> needs a message queue) -----------------
    // Prime the queue so RegisterHotKey(NULL hwnd) can post WM_HOTKEY to this thread.
    let mut prime = MSG::default();
    // SAFETY: creates/queries the thread message queue and installs the Ctrl+C handler.
    unsafe {
        let _ = PeekMessageW(&mut prime, None, 0, 0, PM_REMOVE);
        let _ = SetConsoleCtrlHandler(Some(console_ctrl_handler), true);
    }
    match os_win::register_hotkey(None, 1, &args.hotkey) {
        Ok(()) => println!("hotkey: '{}' registered (press to save)", args.hotkey),
        Err(os_win::HotkeyError::Conflict(_)) => {
            println!(
                "hotkey: '{}' already taken by another app - saving at end only",
                args.hotkey
            )
        }
        Err(e) => println!("hotkey: registration failed ({e}) - saving at end only"),
    }

    // --- paced capture/encode loop --------------------------------------------
    let frame_dur_us = 1_000_000i64 / args.fps as i64;
    let dur_100ns = 10_000_000i64 / args.fps as i64;
    let segment_frames = ((args.fps as f32 * args.gop_seconds).round() as u32).max(1);
    let run_us = args.seconds as i64 * 1_000_000;

    // Bootstrap the first frame so a static desktop still yields a valid stream.
    let mut last_nv12: Option<Vec<u8>> = None;
    for _ in 0..120 {
        let got = match args.res {
            Some(t) => dup.capture_nv12(t, 50)?.map(|f| f.data),
            None => dup
                .capture(50)?
                .map(|f| to_nv12(&f.data, f.size.width as usize, f.size.height as usize)),
        };
        if let Some(nv) = got {
            last_nv12 = Some(nv);
            break;
        }
    }
    let first = last_nv12.clone().ok_or("could not acquire any frame")?;

    let mut seg_index = 0u64;
    let mut seg_local = 0u32;
    // If the chosen codec's encoder can't be initialized through the MF Sink
    // Writer (e.g. AV1's NV12 input path is rejected), fall back cleanly to H.264.
    let mut enc = match open_segment(&segtmp, seg_index, &cfg) {
        Ok(e) => e,
        Err(err) if cfg.codec != VideoCodec::H264 => {
            println!(
                "  codec {:?} failed to initialize ({err}); falling back to H.264",
                cfg.codec
            );
            cfg.codec = VideoCodec::H264;
            open_segment(&segtmp, seg_index, &cfg)?
        }
        Err(err) => return Err(err),
    };
    let mut audio_writers = open_audio_writers(&segtmp, seg_index, n_audio_tracks, eff_audio_kbps)?;
    // Cumulative samples already encoded per audio track (keeps AAC on the video grid).
    let mut audio_fed: Vec<u64> = vec![0; n_audio_tracks];
    enc.write_nv12(&first, 0, dur_100ns)?;
    seg_local += 1;

    let t0 = Instant::now();
    let mut last_stats = Instant::now();
    let mut frames_since_stats = 1u32;
    let mut frame_index = 1i64;
    let mut save_requested = false;
    let mut logged_cursor = false;
    if let Some(pi) = dup.last_pointer_shape() {
        println!(
            "  (hardware cursor composited: {}x{} kind={} at {},{})",
            pi.width, pi.height, pi.kind, pi.x, pi.y
        );
        logged_cursor = true;
    }
    let mut saved: Vec<PathBuf> = Vec::new();

    loop {
        pump_messages(&mut save_requested);
        drain_audio_tracks(&mut tracks);
        if !RUNNING.load(Ordering::SeqCst) {
            println!("\nCtrl+C received - shutting down cleanly.");
            break;
        }

        let elapsed_us = t0.elapsed().as_micros() as i64;
        // Live bitrate update: takes effect on the NEXT segment (GOP granularity),
        // which is how MF Sink Writer handles dynamic bitrate without a freeze.
        if let (Some(sw), Some(b2)) = (args.switch_after, args.bitrate2)
            && elapsed_us >= sw as i64 * 1_000_000
            && cfg.bitrate_kbps != b2
        {
            cfg.bitrate_kbps = b2;
            println!("  (live bitrate -> {b2} kbps, effective next segment)");
        }
        if elapsed_us >= frame_index * frame_dur_us {
            // Emit frame `frame_index`, sampling the latest desktop pixels.
            let got: Option<Vec<u8>> = match args.res {
                Some(t) => dup.capture_nv12(t, 0)?.map(|f| f.data),
                None => dup
                    .capture(0)?
                    .map(|f| to_nv12(&f.data, f.size.width as usize, f.size.height as usize)),
            };
            if got.is_some() {
                last_nv12 = got;
                if !logged_cursor && let Some(pi) = dup.last_pointer_shape() {
                    println!(
                        "  (hardware cursor composited: {}x{} kind={} at {},{})",
                        pi.width, pi.height, pi.kind, pi.x, pi.y
                    );
                    logged_cursor = true;
                }
            }
            let nv12 = last_nv12
                .clone()
                .ok_or_else(|| std::io::Error::other("lost frame source"))?;
            enc.write_nv12(&nv12, seg_local as i64 * dur_100ns, dur_100ns)?;
            seg_local += 1;
            frame_index += 1;
            frames_since_stats += 1;

            if seg_local >= segment_frames {
                let sidecars = flush_segment_audio(
                    audio_writers,
                    &mut tracks,
                    &mut audio_fed,
                    &segtmp,
                    seg_index,
                    frame_index as u64,
                    args.fps,
                )?;
                let bytes = close_segment(enc, &segtmp, seg_index)?;
                ring.push_multitrack(bytes, sidecars, segment_frames as i64 * frame_dur_us)?;
                seg_index += 1;
                seg_local = 0;
                enc = open_segment(&segtmp, seg_index, &cfg)?;
                audio_writers =
                    open_audio_writers(&segtmp, seg_index, n_audio_tracks, eff_audio_kbps)?;
            }
        } else {
            let wait_us = (frame_index * frame_dur_us - elapsed_us).min(4_000);
            std::thread::sleep(Duration::from_micros(wait_us as u64));
        }

        if save_requested {
            save_requested = false;
            // Flush the in-progress segment (only if it holds frames), then reopen.
            if seg_local > 0 {
                let sidecars = flush_segment_audio(
                    audio_writers,
                    &mut tracks,
                    &mut audio_fed,
                    &segtmp,
                    seg_index,
                    frame_index as u64,
                    args.fps,
                )?;
                let bytes = close_segment(enc, &segtmp, seg_index)?;
                ring.push_multitrack(bytes, sidecars, seg_local as i64 * frame_dur_us)?;
                seg_index += 1;
                seg_local = 0;
            } else {
                discard_audio_writers(audio_writers, &segtmp, seg_index);
                drop(enc);
                let _ = std::fs::remove_file(segtmp.join(format!("seg_{seg_index}.mp4")));
            }
            enc = open_segment(&segtmp, seg_index, &cfg)?;
            audio_writers = open_audio_writers(&segtmp, seg_index, n_audio_tracks, eff_audio_kbps)?;
            export_and_record(&ring, &args.out, &mut saved)?;
        }

        if last_stats.elapsed() >= Duration::from_secs(2) {
            let dt = last_stats.elapsed().as_secs_f64();
            let fps_now = frames_since_stats as f64 / dt;
            println!(
                "  [{:4.1}s] fps={fps_now:5.1}  segments={:<3}  buffer={:>5.1}MB  procRAM={:>4}MB  buffered={:.1}s  audio_tracks={}  encoder={}",
                elapsed_us as f64 / 1e6,
                ring.len(),
                ring.total_bytes() as f64 / 1e6,
                working_set_mb(),
                ring.total_duration_us() as f64 / 1e6,
                n_audio_tracks,
                encoder_vendor_label(m.vendor),
            );
            last_stats = Instant::now();
            frames_since_stats = 0;
        }

        if t0.elapsed().as_micros() as i64 >= run_us {
            break;
        }
    }

    // Flush the final in-progress segment into the ring (skip an empty one -
    // MF Finalize errors on a sink that processed zero samples).
    if seg_local > 0 {
        let sidecars = flush_segment_audio(
            audio_writers,
            &mut tracks,
            &mut audio_fed,
            &segtmp,
            seg_index,
            frame_index as u64,
            args.fps,
        )?;
        let bytes = close_segment(enc, &segtmp, seg_index)?;
        ring.push_multitrack(bytes, sidecars, seg_local as i64 * frame_dur_us)?;
    } else {
        discard_audio_writers(audio_writers, &segtmp, seg_index);
        drop(enc);
        let _ = std::fs::remove_file(segtmp.join(format!("seg_{seg_index}.mp4")));
    }

    // Stop audio readers (they exit within ~100 ms; pending data is kept).
    for t in tracks.iter_mut() {
        t.stop_and_join();
    }

    // Headless verification: always leave at least one playable file.
    if saved.is_empty() && !ring.is_empty() {
        println!("\nNo hotkey save this run - auto-saving the buffered window.");
        export_and_record(&ring, &args.out, &mut saved)?;
    }

    os_win::unregister_hotkey(None, 1);
    let _ = std::fs::remove_dir_all(&segtmp);

    println!("\n=== done ===");
    for p in &saved {
        let mb = std::fs::metadata(p)
            .map(|m| m.len() as f64 / 1e6)
            .unwrap_or(0.0);
        println!("saved clip: {} ({mb:.2} MB)", p.display());
    }
    if saved.is_empty() {
        println!("no clip saved (ring empty)");
    }
    Ok(())
}

/// Open a fresh GOP-aligned MP4 segment (its first frame is always an IDR).
fn open_segment(
    segtmp: &std::path::Path,
    index: u64,
    cfg: &EncoderConfig,
) -> Result<H264SinkWriter, Box<dyn std::error::Error>> {
    let path = segtmp.join(format!("seg_{index}.mp4"));
    Ok(H264SinkWriter::new(path.to_str().unwrap(), cfg)?)
}

/// Finish a segment, read its bytes, delete the temp file, return the MP4 bytes.
fn close_segment(
    enc: H264SinkWriter,
    segtmp: &std::path::Path,
    index: u64,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    enc.finish()?;
    let path = segtmp.join(format!("seg_{index}.mp4"));
    let bytes = std::fs::read(&path)?;
    let _ = std::fs::remove_file(&path);
    Ok(bytes)
}

/// Losslessly stitch the current ring into one playable MP4 in `out`; push its path.
fn export_and_record(
    ring: &ReplayRing,
    out: &std::path::Path,
    saved: &mut Vec<PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    if ring.is_empty() {
        return Ok(());
    }
    let path = out.join(timestamp_name());
    let stats = ring.export(&path)?;
    println!(
        "  >>> SAVED {}  ({segments} segments, {samples} frames, {kf} keyframes, {dur:.1}s, audio_tracks={at}, audio_frames={af})",
        path.display(),
        segments = stats.segments,
        samples = stats.total_samples,
        kf = stats.keyframes,
        dur = stats.total_duration_us as f64 / 1e6,
        at = stats.audio_tracks,
        af = stats.audio_samples,
    );
    saved.push(path);
    Ok(())
}
