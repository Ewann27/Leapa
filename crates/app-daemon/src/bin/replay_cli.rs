//! `replay_cli` — end-to-end **instant-replay** smoke binary.
//!
//! Wires the full pipeline on real hardware with zero DLL injection:
//!
//! ```text
//! os-win (monitor + owning-GPU LUID)
//!   -> capture-engine  (DXGI Desktop Duplication, bound to the LUID)
//!   -> encoder-mft     (MF Sink Writer H.264, MF_LOW_LATENCY — hardware AMF/NVENC/QSV)
//!   -> replay-buffer   (GOP-aligned rolling MP4 segment ring: RAM / Disk / Hybrid)
//!   -> RegisterHotKey  (Ctrl+Alt+S by default) -> lossless stitch -> playable .mp4
//! ```
//!
//! It prints live stats (FPS, segment count, buffer MB, process RAM, encoder
//! vendor) every 2 s, saves a clip on the global hotkey, and (for headless
//! verification) also auto-saves the buffered window when the run ends or on
//! Ctrl+C. See `AGENTS.md` — `MF_LOW_LATENCY` is a hard invariant baked into
//! `encoder-mft`; do not remove it.
//!
//! Run a live 30 s test on your machine:
//! ```text
//! cargo run -p app-daemon --bin replay_cli --release -- \
//!   --monitor 0 --seconds 30 --fps 30 --bitrate 8000 \
//!   --mode ram --hotkey "ctrl+alt+s" --out D:\leapa-test
//! ```

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use capture_engine::{AdapterLuidArg, DxgiDuplication, resolution_preset, to_nv12};
use core_types::{BufferMode, EncoderConfig, Resolution, VideoCodec};
use encoder_mft::H264SinkWriter;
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
        }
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
    Ok(a)
}

fn print_usage() {
    println!(
        "leapa replay_cli — instant-replay smoke binary\n\
         \n\
         USAGE: replay_cli [FLAGS]\n\
         \x20 --monitor <n>     monitor index (default 0)\n\
         \x20 --seconds <n>     rolling window 10..600 (default 30)\n\
         \x20 --fps <n>         capture/encode fps 1..240 (default 30)\n\
         \x20 --res <preset>    480p|720p|1080p|1440p|4k|native (default native)\n\
         \x20 --codec <c>       h264|hevc|av1 (default h264; falls back if unsupported)\n\
         \x20 --bitrate2 <k>    switch to this bitrate after --switch-after seconds\n\
         \x20 --switch-after <s> seconds before switching to --bitrate2\n\
         \x20 --bitrate <kbps>  target bitrate 1000..80000 (default 8000)\n\
         \x20 --mode <m>        ram | disk | hybrid (default ram)\n\
         \x20 --gop <sec>       segment / keyframe seconds (default 2.0)\n\
         \x20 --hotkey <combo>  save hotkey (default \"ctrl+alt+s\")\n\
         \x20 --out <dir>       output directory (default .)\n\
         \x20 --no-cursor       do not composite the hardware mouse cursor\n"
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
                "hotkey: '{}' already taken by another app — saving at end only",
                args.hotkey
            )
        }
        Err(e) => println!("hotkey: registration failed ({e}) — saving at end only"),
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
        if !RUNNING.load(Ordering::SeqCst) {
            println!("\nCtrl+C received — shutting down cleanly.");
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
                let bytes = close_segment(enc, &segtmp, seg_index)?;
                ring.push(bytes, segment_frames as i64 * frame_dur_us)?;
                seg_index += 1;
                seg_local = 0;
                enc = open_segment(&segtmp, seg_index, &cfg)?;
            }
        } else {
            let wait_us = (frame_index * frame_dur_us - elapsed_us).min(4_000);
            std::thread::sleep(Duration::from_micros(wait_us as u64));
        }

        if save_requested {
            save_requested = false;
            // Flush the in-progress segment (only if it holds frames), then reopen.
            if seg_local > 0 {
                let bytes = close_segment(enc, &segtmp, seg_index)?;
                ring.push(bytes, seg_local as i64 * frame_dur_us)?;
                seg_index += 1;
                seg_local = 0;
            } else {
                drop(enc);
                let _ = std::fs::remove_file(segtmp.join(format!("seg_{seg_index}.mp4")));
            }
            enc = open_segment(&segtmp, seg_index, &cfg)?;
            export_and_record(&ring, &args.out, &mut saved)?;
        }

        if last_stats.elapsed() >= Duration::from_secs(2) {
            let dt = last_stats.elapsed().as_secs_f64();
            let fps_now = frames_since_stats as f64 / dt;
            println!(
                "  [{:4.1}s] fps={fps_now:5.1}  segments={:<3}  buffer={:>5.1}MB  procRAM={:>4}MB  buffered={:.1}s  encoder={}",
                elapsed_us as f64 / 1e6,
                ring.len(),
                ring.total_bytes() as f64 / 1e6,
                working_set_mb(),
                ring.total_duration_us() as f64 / 1e6,
                encoder_vendor_label(m.vendor),
            );
            last_stats = Instant::now();
            frames_since_stats = 0;
        }

        if t0.elapsed().as_micros() as i64 >= run_us {
            break;
        }
    }

    // Flush the final in-progress segment into the ring (skip an empty one —
    // MF Finalize errors on a sink that processed zero samples).
    if seg_local > 0 {
        let bytes = close_segment(enc, &segtmp, seg_index)?;
        ring.push(bytes, seg_local as i64 * frame_dur_us)?;
    } else {
        drop(enc);
        let _ = std::fs::remove_file(segtmp.join(format!("seg_{seg_index}.mp4")));
    }

    // Headless verification: always leave at least one playable file.
    if saved.is_empty() && !ring.is_empty() {
        println!("\nNo hotkey save this run — auto-saving the buffered window.");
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
        "  >>> SAVED {}  ({segments} segments, {samples} frames, {kf} keyframes, {dur:.1}s)",
        path.display(),
        segments = stats.segments,
        samples = stats.total_samples,
        kf = stats.keyframes,
        dur = stats.total_duration_us as f64 / 1e6,
    );
    saved.push(path);
    Ok(())
}
