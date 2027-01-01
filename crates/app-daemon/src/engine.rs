//! Unified headless orchestrator (Slice 3c): wires os-win, capture-engine,
//! audio-engine, encoder-mft, replay-buffer and overlay-win32 together behind
//! the daemon's hotkeys, tray menu, quick-settings panel and named-pipe IPC.
//!
//! Invariants preserved from earlier slices: `MF_LOW_LATENCY` (inside
//! `H264SinkWriter`), the empty-segment finalize guard (video + AAC writers),
//! the DXGI cursor-shape cache (inside `DxgiDuplication`), the process-loopback
//! `VT_BLOB + ManuallyDrop` activation (inside audio-engine), cumulative
//! `audio_fed[k]` accounting per audio track, and the toast/panel
//! `resize → draw → update` order (inside overlay-win32). The daemon never sets
//! `WDA_EXCLUDEFROMCAPTURE` and spawns zero WebView2 processes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use audio_engine::{
    AudioBlock, AudioError, LoopbackMode, MicCapture, ProAudio, ProcessLoopback,
    discover_audio_sessions,
};
use capture_engine::{AdapterLuidArg, DxgiDuplication, to_nv12};
use core_types::{
    AudioConfig, AudioSessionInfo, ClipMetadata, ClipSummary, DaemonSnapshot, DaemonStats,
    EncoderConfig, FolderKind, HotkeyAction, HotkeyStatus, IpcCommand, IpcEvent, MonitorId,
    Resolution, TimeRange, VideoCodec,
};
use encoder_mft::{AacTrackWriter, H264SinkWriter, nearest_supported_aac_bitrate};
use os_win::GpuVendor;
use overlay_win32::{
    PanelCommand, PanelState, PositionPicker, QuickPanel, ReplayDuration, ToastKind, ToastWindow,
    render_brand_icon_rgba,
};
use replay_buffer::{BufferConfig, ReplayRing};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, SetConsoleCtrlHandler,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage, WM_HOTKEY,
};
use windows::core::BOOL;

use crate::chime;
use crate::config::{
    Config, Hotkeys, MAX_REPLAY_SECS, MIN_REPLAY_SECS, is_theme_id, snap_aac_bitrate,
};
use crate::devices;
use crate::ipc;
use crate::quota;
use crate::tray::{TrayCommand, TrayIcon, open_folder};

const HK_SAVE_CLIP: i32 = 1;
const HK_BOOKMARK: i32 = 2;
const HK_TOGGLE_REPLAY: i32 = 3;
const HK_TOGGLE_MIC: i32 = 4;
const HK_QUICK_PANEL: i32 = 5;

static RUNNING: AtomicBool = AtomicBool::new(true);

unsafe extern "system" fn console_ctrl_handler(ctrl: u32) -> BOOL {
    if ctrl == CTRL_C_EVENT || ctrl == CTRL_BREAK_EVENT || ctrl == CTRL_CLOSE_EVENT {
        RUNNING.store(false, Ordering::SeqCst);
        BOOL(1)
    } else {
        BOOL(0)
    }
}

/// Number of `msedgewebview2.exe` processes whose parent is THIS process.
/// The headless daemon must always report 0: it never creates a WebView2.
pub fn webview2_children_of_self() -> u32 {
    webview2_children_of(unsafe { GetCurrentProcessId() })
}

/// Count direct child processes of `parent_pid` whose image name contains
/// `msedgewebview2` (case-insensitive).
pub fn webview2_children_of(parent_pid: u32) -> u32 {
    let mut count = 0u32;
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return 0;
        };
        if snap == HANDLE::default() {
            return 0;
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                if entry.th32ParentProcessID == parent_pid {
                    let end = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let name =
                        String::from_utf16_lossy(&entry.szExeFile[..end]).to_ascii_lowercase();
                    if name.contains("msedgewebview2") {
                        count += 1;
                    }
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    count
}

fn vendor_label(v: GpuVendor) -> &'static str {
    match v {
        GpuVendor::Nvidia => "NVENC",
        GpuVendor::Amd => "AMF",
        GpuVendor::Intel => "QSV",
        GpuVendor::Software => "MF-Software",
        GpuVendor::Other(_) => "MF-Unknown",
    }
}

// ---------------------------------------------------------------------------
// Audio tracks (canonical 48 kHz stereo float32 -> AAC-LC sidecar per segment)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum TrackSpec {
    Include { pid: u32, label: String },
    Mic { gain_pct: f32 },
}

impl TrackSpec {
    fn describe(&self) -> String {
        match self {
            TrackSpec::Include { pid, label } => format!("INCLUDE pid {pid} ({label})"),
            TrackSpec::Mic { gain_pct } => format!("MICROPHONE gain {gain_pct:.0}%"),
        }
    }
}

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
    }
    fn drain(&mut self) {
        while let Ok(samples) = self.rx.try_recv() {
            self.pending.extend_from_slice(&samples);
        }
    }
}

/// Spawn a capture reader thread. `mic_muted` (mic track only) turns blocks
/// into silence without stopping the clock, so the track timeline stays intact.
fn spawn_track(
    spec: &TrackSpec,
    mic_muted: Option<Arc<AtomicBool>>,
    mic_gain: Option<Arc<AtomicU32>>,
) -> Result<TrackRuntime, String> {
    let (ready_tx, ready_rx) = channel::<Result<(), String>>();
    let (blk_tx, blk_rx) = channel::<Vec<f32>>();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    let spec_owned = spec.clone();
    let join = std::thread::spawn(move || {
        let _pro = ProAudio::enter();
        let opened: Result<TrackSource, AudioError> = match spec_owned {
            TrackSpec::Include { pid, .. } => {
                ProcessLoopback::new(pid, LoopbackMode::IncludeTargetTree).map(TrackSource::Loop)
            }
            TrackSpec::Mic { gain_pct: _ } => MicCapture::open_default().map(|mut m| {
                // Gain is applied per block from the shared atomic so the
                // Settings slider takes effect live (no restart).
                m.set_gain_percent(100.0);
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
                    let mut samples = match &mic_muted {
                        Some(flag) if flag.load(Ordering::SeqCst) => {
                            vec![0.0f32; block.samples.len()]
                        }
                        _ => block.samples,
                    };
                    if let Some(g) = &mic_gain {
                        let gain = f32::from_bits(g.load(Ordering::Relaxed));
                        if (gain - 1.0).abs() > 1e-4 {
                            for s in samples.iter_mut() {
                                *s = audio_engine::apply_gain(*s, gain);
                            }
                        }
                    }
                    if blk_tx.send(samples).is_err() {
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

/// Cumulative AAC-LC frames (1024 samples @ 48 kHz) covering `video_frames_total`
/// video frames at `fps`: `round(frames * 48000 / (fps * 1024))`.
fn aac_frames_for_video(video_frames_total: u64, fps: u32) -> u64 {
    let num = video_frames_total as u128 * 48_000;
    let den = fps.max(1) as u128 * 1024;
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

/// Feed each track's AAC writer up to the cumulative video-derived target and
/// finish its sidecar. `audio_fed[k]` is CUMULATIVE across segments (core 2c
/// invariant) — never compare a fresh writer's count against the target.
fn flush_segment_audio(
    writers: Vec<AacTrackWriter>,
    tracks: &mut [TrackRuntime],
    audio_fed: &mut [u64],
    segtmp: &Path,
    seg_index: u64,
    video_frames_total: u64,
    fps: u32,
) -> Result<Vec<Vec<u8>>, Box<dyn std::error::Error>> {
    for t in tracks.iter_mut() {
        t.drain();
    }
    let target_samples = aac_frames_for_video(video_frames_total, fps) as usize * 1024;
    let mut sidecars = Vec::with_capacity(writers.len());
    for (k, mut w) in writers.into_iter().enumerate() {
        let mut need = target_samples.saturating_sub(audio_fed[k] as usize);
        if need == 0 {
            need = 1024; // never finalize an AAC sink that received nothing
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

fn discard_audio_writers(writers: Vec<AacTrackWriter>, segtmp: &Path, seg_index: u64) {
    let n = writers.len();
    drop(writers);
    for k in 0..n {
        let _ = std::fs::remove_file(segtmp.join(format!("seg_{seg_index}_a{k}.mp4")));
    }
}

fn close_video_segment(
    enc: H264SinkWriter,
    segtmp: &Path,
    index: u64,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    enc.finish()?;
    let path = segtmp.join(format!("seg_{index}.mp4"));
    let bytes = std::fs::read(&path)?;
    let _ = std::fs::remove_file(&path);
    Ok(bytes)
}

fn register_hotkeys(hk: &Hotkeys) -> Vec<HotkeyStatus> {
    use HotkeyAction::*;
    let entries: [(i32, HotkeyAction, &str, &str); 5] = [
        (HK_SAVE_CLIP, SaveClip, hk.save_clip.as_str(), "save clip"),
        (HK_BOOKMARK, DropBookmark, hk.bookmark.as_str(), "bookmark"),
        (
            HK_TOGGLE_REPLAY,
            ToggleRecording,
            hk.toggle_replay.as_str(),
            "toggle replay",
        ),
        (
            HK_TOGGLE_MIC,
            ToggleMic,
            hk.toggle_mic.as_str(),
            "toggle mic",
        ),
        (
            HK_QUICK_PANEL,
            QuickPanel,
            hk.quick_panel.as_str(),
            "quick panel",
        ),
    ];
    let mut out = Vec::with_capacity(entries.len());
    for (i, (id, action, combo, name)) in entries.iter().enumerate() {
        let duplicate = entries
            .iter()
            .enumerate()
            .any(|(j, (_, _, other, _))| j != i && other.eq_ignore_ascii_case(combo));
        let (ok, detail) = if combo.trim().is_empty() {
            (false, "no shortcut set".to_string())
        } else if duplicate {
            (false, "duplicate of another Leapa hotkey".to_string())
        } else {
            match os_win::register_hotkey(None, *id, combo) {
                Ok(()) => (true, String::new()),
                Err(os_win::HotkeyError::Conflict(_)) => {
                    (false, "already taken by another app".to_string())
                }
                Err(e) => (false, e.to_string()),
            }
        };
        if ok {
            println!("hotkey {name}: '{combo}'");
        } else {
            println!("hotkey {name}: '{combo}' unavailable ({detail})");
        }
        out.push(HotkeyStatus {
            action: *action,
            combo: (*combo).to_string(),
            ok,
            detail,
        });
    }
    out
}
fn unregister_hotkeys() {
    for id in [
        HK_SAVE_CLIP,
        HK_BOOKMARK,
        HK_TOGGLE_REPLAY,
        HK_TOGGLE_MIC,
        HK_QUICK_PANEL,
    ] {
        os_win::unregister_hotkey(None, id);
    }
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

/// Background dialog results (folder picker, toast position picker) delivered
/// to the main loop so the capture loop never blocks on modal UI.
enum BgMsg {
    Folder {
        kind: FolderKind,
        path: Option<String>,
    },
    Toast {
        confirmed: bool,
        placement: overlay_win32::ToastPlacement,
    },
}

struct Runtime {
    cfg: Config,
    cfg_path: PathBuf,
    clips_dir: PathBuf,
    segtmp: PathBuf,
    ring: ReplayRing,
    enc_cfg: EncoderConfig,
    /// Startup snapshot of the output resolution (`None` = native capture path).
    /// Settings marked "applies on next restart" update `cfg` for the next run
    /// only and must never be read live by the capture loop.
    out_res: Option<Resolution>,
    encoder_label: String,
    caps: encoder_mft::EncoderCaps,
    vendor_ev: core_types::EncoderVendor,
    dup: DxgiDuplication,
    monitors: Vec<os_win::MonitorInfo>,
    // audio
    tracks: Vec<TrackRuntime>,
    n_tracks: usize,
    audio_labels: Vec<String>,
    eff_audio_kbps: u32,
    audio_fed: Vec<u64>,
    mic_muted: Arc<AtomicBool>,
    mic_gain: Arc<AtomicU32>,
    // segment / capture state
    seg_index: u64,
    seg_local: u32,
    enc: Option<H264SinkWriter>,
    audio_writers: Vec<AacTrackWriter>,
    codec_fallback_done: bool,
    had_encoder_failure: bool,
    last_nv12: Option<Vec<u8>>,
    frame_index: i64,
    segment_frames: u32,
    dur_100ns: i64,
    frame_dur_us: i64,
    next_frame_at: Instant,
    fps_window_frames: u32,
    fps_now: f32,
    // game detection
    game_detected: bool,
    game: Option<(String, String)>,
    game_checked_at: Instant,
    bookmarked: bool,
    // ui / ipc
    toast: ToastWindow,
    panel: QuickPanel,
    _tray: TrayIcon,
    chime_wav: Option<Vec<u8>>,
    snapshot: Arc<Mutex<DaemonSnapshot>>,
    evt_tx: Sender<IpcEvent>,
    hotkey_status: Vec<HotkeyStatus>,
    bg_tx: Sender<BgMsg>,
    // stats
    started_at: Instant,
    last_stats: Instant,
    stats_ticks: u32,
    last_quota: Instant,
}

impl Runtime {
    fn emit(&self, evt: IpcEvent) {
        let _ = self.evt_tx.send(evt);
    }

    fn push_toast(&mut self, kind: &ToastKind) {
        if let Err(e) = self.toast.show(kind, &self.cfg.toast_placement, 0) {
            println!("  toast error: {e}");
        }
    }

    fn panel_state(&self) -> PanelState {
        PanelState {
            replay_enabled: self.cfg.replay_enabled,
            desktop_capture: self.cfg.desktop_capture,
            game_capture: self.cfg.game_capture,
            mic_muted: !self.cfg.mic_on,
            replay_duration: ReplayDuration::from_seconds(self.cfg.replay_duration_secs),
            buffer_mode: self.cfg.buffer_mode,
        }
    }

    /// Persist the config and keep the quick panel in sync with it.
    fn persist_cfg(&mut self) {
        self.cfg = self.cfg.clone().sanitized();
        if let Err(e) = self.cfg.save(&self.cfg_path) {
            eprintln!("config save failed: {e}");
        }
        let ps = self.panel_state();
        let _ = self.panel.set_state(&ps);
    }

    fn reload_hotkeys(&mut self) {
        unregister_hotkeys();
        self.hotkey_status = register_hotkeys(&self.cfg.hotkeys);
        self.notify_changed();
    }

    /// Refresh the cached snapshot (clips + settings + hotkey status) and push
    /// it to the attached UI so Settings reflects the change immediately.
    fn notify_changed(&mut self) {
        let _ = self.refresh_snapshot();
        let snap = self.snapshot.lock().ok().map(|g| g.clone());
        if let Some(snap) = snap {
            self.emit(IpcEvent::Snapshot(Box::new(snap)));
        }
    }

    fn handle_bg(&mut self, msg: BgMsg) {
        match msg {
            BgMsg::Folder { kind, path } => {
                if let Some(path) = path.as_deref() {
                    let p = PathBuf::from(path);
                    if let Err(e) = std::fs::create_dir_all(&p) {
                        self.emit(IpcEvent::Error {
                            code: "folder_failed".into(),
                            message: format!("{path}: {e}"),
                        });
                        return;
                    }
                    match kind {
                        FolderKind::Clips => {
                            self.cfg.clips_dir = p.clone();
                            self.clips_dir = p.clone();
                            self.run_quota();
                        }
                        FolderKind::Temp => self.cfg.temp_dir = p.clone(),
                    }
                    self.persist_cfg();
                    self.notify_changed();
                }
                self.emit(IpcEvent::FolderPicked { kind, path });
            }
            BgMsg::Toast {
                confirmed,
                placement,
            } => {
                if confirmed {
                    self.cfg.toast_placement = placement;
                    self.persist_cfg();
                    self.notify_changed();
                }
                self.emit(IpcEvent::ToastPlacementPicked {
                    confirmed,
                    anchor: format!("{:?}", self.cfg.toast_placement.anchor),
                });
            }
        }
    }
    fn refresh_snapshot(&mut self) -> DaemonStats {
        let files = quota::scan_clips(&self.clips_dir, &self.cfg.pinned_clips);
        let clips: Vec<ClipSummary> = files
            .iter()
            .map(|f| ClipSummary {
                id: f.id.clone(),
                path: f.path.to_string_lossy().to_string(),
                size_bytes: f.bytes,
                pinned: f.pinned,
            })
            .collect();
        let stats = DaemonStats {
            replay_enabled: self.cfg.replay_enabled,
            desktop_capture: self.cfg.desktop_capture,
            game_capture: self.cfg.game_capture,
            mic_muted: !self.cfg.mic_on,
            replay_duration_secs: self.cfg.replay_duration_secs,
            buffer_mode: self.cfg.buffer_mode,
            fps: self.fps_now,
            segments: self.ring.len(),
            buffered_seconds: self.ring.total_duration_us() as f32 / 1e6,
            buffer_bytes: self.ring.total_bytes() as u64,
            clips_count: clips.len(),
            clips_bytes: clips.iter().map(|c| c.size_bytes).sum(),
            webview2_children: webview2_children_of_self(),
            encoder: self.encoder_label.clone(),
            audio_tracks: self.audio_labels.clone(),
        };
        let mut settings = serde_json::to_value(&self.cfg).unwrap_or(serde_json::Value::Null);
        if let Some(obj) = settings.as_object_mut() {
            // Injected for the Settings monitor selector (not part of config.json).
            let monitors: Vec<serde_json::Value> = self
                .monitors
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    serde_json::json!({
                        "index": i,
                        "label": format!(
                            "Display {} · {}×{} @ {} Hz",
                            i + 1,
                            m.width(),
                            m.height(),
                            m.refresh_hz
                        ),
                    })
                })
                .collect();
            obj.insert("monitors".into(), serde_json::Value::Array(monitors));
        }
        if let Ok(mut guard) = self.snapshot.lock() {
            *guard = DaemonSnapshot {
                stats: stats.clone(),
                clips,
                settings,
                hotkey_status: self.hotkey_status.clone(),
            };
        }
        stats
    }

    fn update_stats(&mut self, force_print: bool) {
        let stats = self.refresh_snapshot();
        self.emit(IpcEvent::Stats(stats.clone()));
        self.stats_ticks += 1;
        if force_print || self.stats_ticks % 3 == 0 {
            println!(
                "[{:5.1}s] replay={} fps={:4.1} segments={} buffered={:.1}s buffer={:.1}MB clips={} ({:.1}MB) quota={:.1}/{:.1}MB mic={} panel={} webview2_children={} enc={}",
                self.started_at.elapsed().as_secs_f64(),
                if stats.replay_enabled { "on " } else { "off" },
                stats.fps,
                stats.segments,
                stats.buffered_seconds,
                stats.buffer_bytes as f64 / 1e6,
                stats.clips_count,
                stats.clips_bytes as f64 / 1e6,
                self.clips_dir_bytes_gb() * 1024.0,
                self.cfg.quota_gb * 1024.0,
                if stats.mic_muted { "muted" } else { "on" },
                if self.panel.is_visible() {
                    "open"
                } else {
                    "hidden"
                },
                stats.webview2_children,
                stats.encoder,
            );
        }
    }

    /// Clips-folder size in GiB.
    fn clips_dir_bytes_gb(&self) -> f64 {
        quota::scan_clips(&self.clips_dir, &self.cfg.pinned_clips)
            .iter()
            .map(|f| f.bytes)
            .sum::<u64>() as f64
            / (1024.0 * 1024.0 * 1024.0)
    }

    fn run_quota(&mut self) {
        let quota_bytes = self.cfg.quota_bytes();
        match quota::enforce_quota(&self.clips_dir, quota_bytes, &self.cfg.pinned_clips) {
            Ok(rep) => {
                if !rep.deleted.is_empty() {
                    println!(
                        "quota: deleted {} old clip(s) {:?} ({} -> {} bytes; pinned {} bytes kept)",
                        rep.deleted.len(),
                        rep.deleted,
                        rep.bytes_before,
                        rep.bytes_after,
                        rep.pinned_bytes
                    );
                }
                if rep.over_quota {
                    println!(
                        "quota: still over limit ({} bytes vs {} bytes) — pinned clips are never deleted",
                        rep.bytes_after, quota_bytes
                    );
                }
            }
            Err(e) => eprintln!("quota cleanup error: {e}"),
        }
    }

    // --- actions -----------------------------------------------------------

    fn apply_mic_muted(&mut self, muted: bool, with_toast: bool) {
        let already = (!self.cfg.mic_on) == muted;
        if already {
            return;
        }
        self.cfg.mic_on = !muted;
        self.mic_muted.store(muted, Ordering::SeqCst);
        self.persist_cfg();
        if with_toast {
            let kind = if muted {
                ToastKind::MicMuted
            } else {
                ToastKind::MicOn
            };
            self.push_toast(&kind);
        }
    }

    fn bookmark_action(&mut self) {
        let total = self.ring.total_duration_us();
        if total <= 0 || self.ring.is_empty() {
            println!("bookmark: buffer empty — nothing pinned");
            return;
        }
        self.ring.pin_range(0, total);
        self.bookmarked = true;
        println!(
            "bookmark: pinned {} buffered segment(s) ({:.1}s); protection is released after the next Save Clip or at the buffer cap",
            self.ring.len(),
            total as f64 / 1e6
        );
        self.push_toast(&ToastKind::BookmarkAdded);
    }

    fn save_clip_action(&mut self) {
        match self.save_clip() {
            Ok(Some(path)) => println!("clip saved: {}", path.display()),
            Ok(None) => println!("save clip: buffer empty — nothing to save"),
            Err(e) => {
                eprintln!("save clip error: {e}");
                self.push_toast(&ToastKind::EncoderWarning(e.to_string()));
            }
        }
    }

    /// Flush the in-progress segment into the ring (respecting the empty-sink
    /// Finalize guard), export the ring to the clips folder, toast, chime,
    /// emit `ClipSaved`, and re-run the storage quota cleaner.
    fn save_clip(&mut self) -> Result<Option<PathBuf>, Box<dyn std::error::Error>> {
        self.flush_current_segment()?;
        if self.ring.is_empty() {
            return Ok(None);
        }
        let unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let id = format!("leapa_replay_{unix_ms}.mp4");
        let path = self.clips_dir.join(&id);
        let stats = self.ring.export(&path)?;
        let dur_secs = ((stats.total_duration_us.max(0) as u64 + 500_000) / 1_000_000) as u32;
        println!(
            "  >>> SAVED {} ({} segments, {} frames, {:.2}s, audio_tracks={}, audio_frames={})",
            path.display(),
            stats.segments,
            stats.total_samples,
            stats.total_duration_us as f64 / 1e6,
            stats.audio_tracks,
            stats.audio_samples
        );
        self.push_toast(&ToastKind::clip_saved(dur_secs));
        if self.cfg.chime_on_save
            && let Some(wav) = &self.chime_wav
        {
            let _ = chime::play_chime(wav);
        }
        let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let meta = ClipMetadata {
            id,
            created_unix_ms: unix_ms as i64,
            source_monitor: MonitorId(self.cfg.monitor as u32),
            game_exe: self.game.as_ref().map(|g| g.0.clone()),
            window_title: self.game.as_ref().map(|g| g.1.clone()),
            range: TimeRange {
                start_us: 0,
                end_us: stats.total_duration_us,
            },
            encoder: self.enc_cfg.clone(),
            audio: AudioConfig {
                sample_rate: 48_000,
                channels: 2,
                bitrate_kbps: self.eff_audio_kbps,
            },
            file_path: path.to_string_lossy().to_string(),
            size_bytes,
        };
        self.emit(IpcEvent::ClipSaved(meta));
        if self.bookmarked {
            self.ring.unpin_all();
            self.bookmarked = false;
            println!("bookmark protection released (clip saved)");
        }
        self.run_quota();
        let _ = self.refresh_snapshot();
        Ok(Some(path))
    }

    /// Close the current segment: push it (with audio sidecars) to the ring, or
    /// discard it when it holds zero frames (MF Finalize fails `0xC00D4A44`).
    fn flush_current_segment(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if self.enc.is_none() {
            return Ok(());
        }
        let frames = self.seg_local;
        let index = self.seg_index;
        if frames > 0 {
            let sidecars = flush_segment_audio(
                std::mem::take(&mut self.audio_writers),
                &mut self.tracks,
                &mut self.audio_fed,
                &self.segtmp,
                index,
                self.frame_index as u64,
                self.enc_cfg.fps,
            )?;
            let enc = self.enc.take().expect("enc present");
            let bytes = close_video_segment(enc, &self.segtmp, index)?;
            self.ring
                .push_multitrack(bytes, sidecars, frames as i64 * self.frame_dur_us)?;
            self.seg_index += 1;
            self.seg_local = 0;
        } else {
            discard_audio_writers(std::mem::take(&mut self.audio_writers), &self.segtmp, index);
            drop(self.enc.take());
            let _ = std::fs::remove_file(self.segtmp.join(format!("seg_{index}.mp4")));
        }
        Ok(())
    }

    fn open_video_writer(&mut self) -> Result<H264SinkWriter, Box<dyn std::error::Error>> {
        let path = self.segtmp.join(format!("seg_{}.mp4", self.seg_index));
        let p = path.to_str().ok_or("non-unicode segment path")?.to_string();
        match H264SinkWriter::new(&p, &self.enc_cfg) {
            Ok(e) => {
                if self.had_encoder_failure {
                    self.had_encoder_failure = false;
                    self.push_toast(&ToastKind::EncoderRecovered(
                        "hardware encoder active".into(),
                    ));
                }
                Ok(e)
            }
            Err(err) if self.enc_cfg.codec != VideoCodec::H264 && !self.codec_fallback_done => {
                let from = self.enc_cfg.codec;
                self.codec_fallback_done = true;
                self.had_encoder_failure = true;
                println!("  encoder {from:?} init failed ({err}) — falling back to H.264");
                self.enc_cfg.codec = VideoCodec::H264;
                self.emit(IpcEvent::Error {
                    code: "encoder_fallback".into(),
                    message: format!("{from:?} encoder failed ({err}); using H.264"),
                });
                self.push_toast(&ToastKind::EncoderWarning("switched to H.264".into()));
                let _ = self.vendor_ev;
                H264SinkWriter::new(&p, &self.enc_cfg).map_err(|e| e.into())
            }
            Err(err) => Err(err.into()),
        }
    }

    fn bootstrap_frame(&mut self) {
        for _ in 0..120 {
            let got: Option<Vec<u8>> = match self.out_res {
                Some(res) => self
                    .dup
                    .capture_nv12(res, 50)
                    .ok()
                    .flatten()
                    .map(|f| f.data),
                None => self
                    .dup
                    .capture(50)
                    .ok()
                    .flatten()
                    .map(|f| to_nv12(&f.data, f.size.width as usize, f.size.height as usize)),
            };
            if let Some(nv) = got {
                self.last_nv12 = Some(nv);
                return;
            }
        }
    }

    fn tick_capture(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        // Foreground game detection (drives the Game Capture toggle), ~2 Hz.
        if self.game_checked_at.elapsed() >= Duration::from_millis(500) {
            self.game_checked_at = Instant::now();
            let detected = os_win::GameDetector::new()
                .detect(&self.monitors)
                .ok()
                .flatten();
            let is_game = detected.is_some();
            if is_game != self.game_detected {
                self.game_detected = is_game;
            }
            if let Some(g) = detected {
                let changed = self
                    .game
                    .as_ref()
                    .map(|(exe, title)| exe != &g.process_name || title != &g.window_title)
                    .unwrap_or(true);
                self.game = Some((g.process_name.clone(), g.window_title.clone()));
                if changed {
                    println!("game detected: {} — {}", g.process_name, g.window_title);
                    self.emit(IpcEvent::GameDetected {
                        exe: g.process_name,
                        title: g.window_title,
                    });
                }
            }
        }

        let should_capture = self.cfg.replay_enabled
            && (self.cfg.desktop_capture || (self.cfg.game_capture && self.game_detected));

        if !should_capture {
            if self.enc.is_some() {
                self.flush_current_segment()?;
                self.next_frame_at = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(8));
            return Ok(());
        }

        if self.enc.is_none() {
            if self.last_nv12.is_none() {
                self.bootstrap_frame();
            }
            if self.last_nv12.is_none() {
                std::thread::sleep(Duration::from_millis(8));
                return Ok(());
            }
            self.seg_local = 0;
            self.audio_writers = open_audio_writers(
                &self.segtmp,
                self.seg_index,
                self.n_tracks,
                self.eff_audio_kbps,
            )?;
            let enc = self.open_video_writer()?;
            self.enc = Some(enc);
            self.next_frame_at = Instant::now();
            return Ok(());
        }

        // Absolute frame schedule (no drift from per-frame processing time).
        let now = Instant::now();
        if now < self.next_frame_at {
            let wait = (self.next_frame_at - now).as_micros().clamp(1, 4_000) as u64;
            std::thread::sleep(Duration::from_micros(wait));
            return Ok(());
        }

        // Sample the newest desktop frame (non-blocking), keep the last one as
        // a fallback for a static desktop.
        let got: Option<Vec<u8>> = match self.out_res {
            Some(res) => self.dup.capture_nv12(res, 0)?.map(|f| f.data),
            None => self
                .dup
                .capture(0)?
                .map(|f| to_nv12(&f.data, f.size.width as usize, f.size.height as usize)),
        };
        if let Some(nv) = got {
            self.last_nv12 = Some(nv);
        }
        let Some(nv12) = self.last_nv12.clone() else {
            return Ok(());
        };
        let dur = self.dur_100ns;
        if let Some(enc) = self.enc.as_mut() {
            enc.write_nv12(&nv12, self.seg_local as i64 * dur, dur)?;
        }
        self.seg_local += 1;
        self.frame_index += 1;
        self.fps_window_frames += 1;
        let frame_dur = Duration::from_micros(self.frame_dur_us.max(1) as u64);
        let target = self.next_frame_at + frame_dur;
        let after = Instant::now();
        // Stay on the absolute grid; if we fell more than one frame behind
        // (e.g. after a segment flush), re-anchor instead of bursting frames.
        self.next_frame_at = if target + frame_dur < after {
            after
        } else {
            target
        };

        if self.seg_local >= self.segment_frames {
            let sidecars = flush_segment_audio(
                std::mem::take(&mut self.audio_writers),
                &mut self.tracks,
                &mut self.audio_fed,
                &self.segtmp,
                self.seg_index,
                self.frame_index as u64,
                self.enc_cfg.fps,
            )?;
            let enc = self.enc.take().expect("enc present");
            let bytes = close_video_segment(enc, &self.segtmp, self.seg_index)?;
            self.ring.push_multitrack(
                bytes,
                sidecars,
                self.segment_frames as i64 * self.frame_dur_us,
            )?;
            self.seg_index += 1;
            self.seg_local = 0;
            self.audio_writers = open_audio_writers(
                &self.segtmp,
                self.seg_index,
                self.n_tracks,
                self.eff_audio_kbps,
            )?;
            let enc = self.open_video_writer()?;
            self.enc = Some(enc);
        }
        Ok(())
    }

    // --- input dispatch ----------------------------------------------------

    fn handle_hotkey(&mut self, id: i32) {
        match id {
            HK_SAVE_CLIP => self.save_clip_action(),
            HK_BOOKMARK => self.bookmark_action(),
            HK_TOGGLE_REPLAY => {
                self.cfg.replay_enabled = !self.cfg.replay_enabled;
                self.persist_cfg();
                println!(
                    "replay: {}",
                    if self.cfg.replay_enabled { "on" } else { "off" }
                );
            }
            HK_TOGGLE_MIC => {
                // Currently on -> mute; currently muted -> unmute.
                let new_muted = self.cfg.mic_on;
                self.apply_mic_muted(new_muted, true);
                println!(
                    "microphone: {}",
                    if !self.cfg.mic_on { "muted" } else { "on" }
                );
            }
            HK_QUICK_PANEL => {
                let ps = self.panel_state();
                match self.panel.toggle(&ps, self.cfg.monitor) {
                    Ok(v) => println!("quick panel: {}", if v { "opened" } else { "closed" }),
                    Err(e) => println!("quick panel error: {e}"),
                }
            }
            _ => {}
        }
    }

    fn handle_tray(&mut self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::OpenApp => {
                println!(
                    "tray: Open App (the Phase 4 Tauri UI attaches to {} when opened)",
                    ipc::PIPE_NAME
                );
                let _ = self.refresh_snapshot();
            }
            TrayCommand::SaveClip => self.save_clip_action(),
            TrayCommand::DropBookmark => self.bookmark_action(),
            TrayCommand::ToggleReplay => self.handle_hotkey(HK_TOGGLE_REPLAY),
            TrayCommand::ToggleMic => self.handle_hotkey(HK_TOGGLE_MIC),
            TrayCommand::OpenClipsFolder => {
                let ok = open_folder(&self.clips_dir);
                println!(
                    "tray: Open Clips Folder {} -> {ok}",
                    self.clips_dir.display()
                );
            }
            TrayCommand::Quit => {
                println!("tray: Quit");
                RUNNING.store(false, Ordering::SeqCst);
            }
        }
    }

    fn handle_panel(&mut self, cmd: PanelCommand) {
        match cmd {
            PanelCommand::SetReplayEnabled(v) => {
                self.cfg.replay_enabled = v;
                self.persist_cfg();
            }
            PanelCommand::SetDesktopCapture(v) => {
                self.cfg.desktop_capture = v;
                self.persist_cfg();
            }
            PanelCommand::SetGameCapture(v) => {
                self.cfg.game_capture = v;
                self.persist_cfg();
            }
            PanelCommand::SetMicMuted(m) => {
                // The panel itself is the feedback here; no extra toast on top of it.
                self.apply_mic_muted(m, false);
            }
            PanelCommand::SetReplayDuration(d) => {
                self.cfg.replay_duration_secs = d.seconds();
                self.ring
                    .set_window(self.cfg.replay_duration_secs, self.cfg.ring_max_bytes());
                self.persist_cfg();
            }
            PanelCommand::SetBufferMode(m) => {
                self.cfg.buffer_mode = m;
                self.ring.set_mode(m);
                self.persist_cfg();
            }
            PanelCommand::CloseRequested => {}
        }
    }

    fn handle_ipc(&mut self, cmd: IpcCommand) {
        match cmd {
            IpcCommand::SaveClip => self.save_clip_action(),
            IpcCommand::SaveBookmark { .. } => self.bookmark_action(),
            IpcCommand::StartBuffer { monitor, mode } => {
                self.cfg.replay_enabled = true;
                self.cfg.monitor = monitor.0 as usize;
                self.cfg.buffer_mode = mode;
                self.ring.set_mode(mode);
                self.persist_cfg();
            }
            IpcCommand::StopBuffer => {
                self.cfg.replay_enabled = false;
                self.persist_cfg();
            }
            IpcCommand::SetReplayEnabled { enabled } => {
                self.cfg.replay_enabled = enabled;
                self.persist_cfg();
            }
            IpcCommand::SetDesktopCapture { enabled } => {
                self.cfg.desktop_capture = enabled;
                self.persist_cfg();
            }
            IpcCommand::SetGameCapture { enabled } => {
                self.cfg.game_capture = enabled;
                self.persist_cfg();
            }
            IpcCommand::SetMicMuted { muted } => self.apply_mic_muted(muted, true),
            IpcCommand::SetReplayDuration { seconds } => {
                let s = seconds.clamp(MIN_REPLAY_SECS, MAX_REPLAY_SECS);
                self.cfg.replay_duration_secs = s;
                self.ring.set_window(s, self.cfg.ring_max_bytes());
                self.persist_cfg();
            }
            IpcCommand::SetBufferMode { mode } => {
                self.cfg.buffer_mode = mode;
                self.ring.set_mode(mode);
                self.persist_cfg();
            }
            IpcCommand::SetHotkey { action, combo } => {
                use core_types::HotkeyAction::*;
                let combo = combo.trim().to_ascii_lowercase();
                match action {
                    SaveClip => self.cfg.hotkeys.save_clip = combo,
                    DropBookmark => self.cfg.hotkeys.bookmark = combo,
                    ToggleRecording => self.cfg.hotkeys.toggle_replay = combo,
                    ToggleMic => self.cfg.hotkeys.toggle_mic = combo,
                    QuickPanel => self.cfg.hotkeys.quick_panel = combo,
                    ToggleOverlay => {}
                }
                self.persist_cfg();
                self.reload_hotkeys();
            }
            IpcCommand::ExportClip { clip_id, .. } => {
                self.emit(IpcEvent::Error {
                    code: "export_not_wired".into(),
                    message: format!(
                        "ExportClip({clip_id}): export presets arrive with the Phase 4 editor"
                    ),
                });
            }
            // ---- Settings dashboard (Slice 4b) ---------------------------
            IpcCommand::SetMonitor { monitor } => {
                self.cfg.monitor = monitor.min(15) as usize;
                self.persist_cfg();
                self.notify_changed();
            }
            IpcCommand::SetResolution { width, height } => {
                self.cfg.resolution = if width == 0 || height == 0 {
                    None
                } else {
                    Some((width.max(160), height.max(120)))
                };
                self.persist_cfg();
                self.notify_changed();
            }
            IpcCommand::SetFps { fps } => {
                self.cfg.fps = fps.clamp(1, 240);
                self.persist_cfg();
                self.notify_changed();
            }
            IpcCommand::SetBitrate { kbps } => {
                self.cfg.bitrate_kbps = kbps.clamp(2_000, 80_000);
                self.persist_cfg();
                self.notify_changed();
            }
            IpcCommand::SetCodec { codec } => {
                let supported = match codec {
                    VideoCodec::H264 => true,
                    VideoCodec::Hevc => self.caps.hevc,
                    VideoCodec::Av1 => self.caps.av1,
                };
                if !supported {
                    self.emit(IpcEvent::Error {
                        code: "codec_unsupported".into(),
                        message: format!("{codec:?} has no hardware encoder on this GPU"),
                    });
                    return;
                }
                self.cfg.codec = codec;
                self.persist_cfg();
                self.notify_changed();
            }
            IpcCommand::SetCaptureCursor { enabled } => {
                self.cfg.capture_cursor = enabled;
                self.dup.set_capture_cursor(enabled);
                self.persist_cfg();
                self.notify_changed();
            }
            IpcCommand::SetRamCap { mb } => {
                self.cfg.ram_cap_mb = mb.clamp(16, 65_536);
                self.persist_cfg();
                self.notify_changed();
            }
            IpcCommand::SetQuotaGb { gb } => {
                if gb.is_finite() {
                    self.cfg.quota_gb = gb.clamp(0.0, 1_000.0);
                }
                self.persist_cfg();
                self.run_quota();
                self.notify_changed();
            }
            IpcCommand::PickFolder { kind } => {
                let tx = self.bg_tx.clone();
                std::thread::spawn(move || {
                    let title = match kind {
                        FolderKind::Clips => "Choose the Leapa clips folder",
                        FolderKind::Temp => "Choose the Leapa temp buffer folder",
                    };
                    let path = devices::pick_folder(title);
                    let _ = tx.send(BgMsg::Folder { kind, path });
                });
            }
            IpcCommand::SetMicGain { pct } => {
                if pct.is_finite() {
                    self.cfg.mic_gain_pct = pct.clamp(0.0, 200.0);
                    self.mic_gain
                        .store(self.cfg.mic_gain_pct.to_bits(), Ordering::Relaxed);
                    self.persist_cfg();
                    self.notify_changed();
                }
            }
            IpcCommand::SetOutputDevice { id } => {
                self.cfg.output_device_id = id.trim().to_string();
                self.persist_cfg();
                self.notify_changed();
            }
            IpcCommand::SetAudioBitrate { kbps } => {
                let snapped = snap_aac_bitrate(kbps);
                self.cfg.audio_bitrate_kbps = snapped;
                self.eff_audio_kbps = snapped;
                self.persist_cfg();
                self.notify_changed();
            }
            IpcCommand::SetIncludeOtherApps { enabled } => {
                self.cfg.include_other_apps = enabled;
                self.persist_cfg();
                self.notify_changed();
            }
            IpcCommand::SetChimeOnSave { enabled } => {
                self.cfg.chime_on_save = enabled;
                self.persist_cfg();
                self.notify_changed();
            }
            IpcCommand::ListAudioSessions => {
                let list: Vec<AudioSessionInfo> = audio_engine::discover_audio_sessions()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|s| AudioSessionInfo {
                        name: s.name,
                        process_name: s.process_name,
                        pid: s.pid,
                        root_pid: s.root_pid,
                        is_system_sounds: s.is_system_sounds,
                    })
                    .collect();
                self.emit(IpcEvent::AudioSessions(list));
            }
            IpcCommand::ListOutputDevices => {
                let list = devices::list_output_devices();
                println!("audio: {} active output device(s)", list.len());
                self.emit(IpcEvent::OutputDevices(list));
            }
            IpcCommand::PickToastPosition => {
                let tx = self.bg_tx.clone();
                let start = self.cfg.toast_placement;
                std::thread::spawn(move || {
                    let res = PositionPicker::new()
                        .and_then(|mut p| p.run(&start, &ToastKind::clip_saved(30)));
                    let msg = match res {
                        Ok(outcome) => BgMsg::Toast {
                            confirmed: outcome.confirmed,
                            placement: outcome.placement,
                        },
                        Err(e) => {
                            eprintln!("toast position picker error: {e}");
                            BgMsg::Toast {
                                confirmed: false,
                                placement: start,
                            }
                        }
                    };
                    let _ = tx.send(msg);
                });
            }
            IpcCommand::SetTheme { theme_id } => {
                let id = theme_id.trim().to_ascii_lowercase();
                if !is_theme_id(&id) {
                    self.emit(IpcEvent::Error {
                        code: "theme_unknown".into(),
                        message: format!("unknown theme id: {id}"),
                    });
                    return;
                }
                self.cfg.theme_id = id;
                self.persist_cfg();
                self.notify_changed();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// run(): build everything, loop until quit
// ---------------------------------------------------------------------------

/// Run the headless daemon until Quit / Ctrl+C (or `run_seconds`, for tests).
pub fn run(config_path: &Path, run_seconds: Option<f32>) -> Result<(), Box<dyn std::error::Error>> {
    RUNNING.store(true, Ordering::SeqCst);
    let cfg = Config::load(config_path);
    cfg.save(config_path)?;
    let clips_dir = Config::resolve_dir(config_path, &cfg.clips_dir);
    let temp_dir = Config::resolve_dir(config_path, &cfg.temp_dir);
    let segtmp = temp_dir.join("segments");
    std::fs::create_dir_all(&clips_dir)?;
    std::fs::create_dir_all(&segtmp)?;

    println!("=== leapa-daemon ===");
    println!("config: {}", config_path.display());
    println!(
        "clips dir: {}  (quota {:.1} GB)",
        clips_dir.display(),
        cfg.quota_gb
    );
    println!("temp dir: {}", segtmp.display());
    println!(
        "settings: replay={} duration={}s desktop={} game={} monitor={} {}x{}@{} {}kbps {:?} gop={}s buffer={:?} ram_cap={}MB mic={} gain={}% audio={}kbps quota={}GB chime={}",
        cfg.replay_enabled,
        cfg.replay_duration_secs,
        cfg.desktop_capture,
        cfg.game_capture,
        cfg.monitor,
        cfg.resolution.map(|r| r.0).unwrap_or(0),
        cfg.resolution.map(|r| r.1).unwrap_or(0),
        cfg.fps,
        cfg.bitrate_kbps,
        cfg.codec,
        cfg.gop_seconds,
        cfg.buffer_mode,
        cfg.ram_cap_mb,
        cfg.mic_on,
        cfg.mic_gain_pct,
        cfg.audio_bitrate_kbps,
        cfg.quota_gb,
        cfg.chime_on_save,
    );

    unsafe {
        let _ = SetConsoleCtrlHandler(Some(console_ctrl_handler), true);
        let _ = GetCurrentProcess();
    }
    let mut prime = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut prime, None, 0, 0, PM_REMOVE);
    }

    // --- capture pipeline ---------------------------------------------------
    let os = os_win::WindowsInfo::detect()?;
    let monitors = os_win::enumerate_monitors()?;
    let monitor = monitors
        .get(cfg.monitor)
        .or_else(|| monitors.first())
        .ok_or("no monitors available")?;
    let target_res = cfg
        .resolution
        .map(|(w, h)| Resolution {
            width: w,
            height: h,
        })
        .unwrap_or(Resolution {
            width: monitor.width(),
            height: monitor.height(),
        });
    let caps = encoder_mft::detect_encoder_caps();
    let mut codec = cfg.codec;
    if !caps.supports(codec) {
        println!("codec {codec:?} unsupported by this adapter — using H.264");
        codec = VideoCodec::H264;
    }
    let encoder_label = format!("{} ({codec:?})", vendor_label(monitor.vendor));
    let vendor_ev = match monitor.vendor {
        GpuVendor::Nvidia => core_types::EncoderVendor::Nvenc,
        GpuVendor::Amd => core_types::EncoderVendor::Amf,
        GpuVendor::Intel => core_types::EncoderVendor::Qsv,
        _ => core_types::EncoderVendor::Software,
    };
    println!(
        "OS build {} (win11={}); monitor {}: {}x{} @{}Hz vendor={:?}; encoder={encoder_label}",
        os.build,
        os.is_win11,
        cfg.monitor,
        monitor.width(),
        monitor.height(),
        monitor.refresh_hz,
        monitor.vendor
    );
    let mut dup = DxgiDuplication::new(
        AdapterLuidArg {
            high: monitor.owning_adapter.high,
            low: monitor.owning_adapter.low,
        },
        monitor.output_index,
    )?;
    dup.set_capture_cursor(cfg.capture_cursor);
    let enc_cfg = EncoderConfig {
        codec,
        fps: cfg.fps,
        bitrate_kbps: cfg.bitrate_kbps,
        gop_seconds: cfg.gop_seconds,
        resolution: target_res,
        ..EncoderConfig::default()
    };
    let ring = {
        let mut r = ReplayRing::new(BufferConfig {
            mode: cfg.buffer_mode,
            window_seconds: cfg.replay_duration_secs,
            max_bytes: cfg.ring_max_bytes(),
            hybrid_ram_cap_bytes: cfg.ram_cap_mb as usize * 1024 * 1024,
            disk_dir: segtmp.clone(),
        });
        r.set_clock(0);
        r
    };

    // --- audio tracks: active app sessions (INCLUDE) + microphone ----------
    let (eff_audio_kbps, _) = nearest_supported_aac_bitrate(cfg.audio_bitrate_kbps);
    let mic_muted = Arc::new(AtomicBool::new(!cfg.mic_on));
    let mic_gain = Arc::new(AtomicU32::new(cfg.mic_gain_pct.to_bits()));
    let mut specs: Vec<TrackSpec> = Vec::new();
    let sessions = discover_audio_sessions().unwrap_or_default();
    let me = std::process::id();
    for s in sessions.iter().filter(|_| cfg.include_other_apps) {
        if s.root_pid == 0 || s.root_pid == me {
            continue;
        }
        if specs
            .iter()
            .any(|t| matches!(t, TrackSpec::Include { pid, .. } if *pid == s.root_pid))
        {
            continue;
        }
        specs.push(TrackSpec::Include {
            pid: s.root_pid,
            label: s.process_name.clone(),
        });
    }
    specs.push(TrackSpec::Mic {
        gain_pct: cfg.mic_gain_pct,
    });
    let mut tracks: Vec<TrackRuntime> = Vec::new();
    let mut audio_labels: Vec<String> = Vec::new();
    for spec in &specs {
        let muted = match spec {
            TrackSpec::Mic { .. } => Some(mic_muted.clone()),
            _ => None,
        };
        let gain = match spec {
            TrackSpec::Mic { .. } => Some(mic_gain.clone()),
            _ => None,
        };
        match spawn_track(spec, muted, gain) {
            Ok(rt) => {
                println!(
                    "  audio track {}: {} -> capturing",
                    tracks.len(),
                    spec.describe()
                );
                audio_labels.push(spec.describe());
                tracks.push(rt);
            }
            Err(e) => println!(
                "  audio track {}: {} -> SKIPPED ({e})",
                tracks.len(),
                spec.describe()
            ),
        }
    }
    let n_tracks = tracks.len();
    if n_tracks > 0 {
        println!("  audio: AAC-LC 48 kHz stereo {eff_audio_kbps} kbps, {n_tracks} track(s)");
    }
    let audio_fed: Vec<u64> = vec![0; n_tracks];

    // --- overlay HUD, tray, IPC, hotkeys ------------------------------------
    let toast = ToastWindow::new()?;
    let panel = QuickPanel::new()?;
    println!(
        "overlay: toast + quick panel ready (font ui={} display={})",
        panel.font_family(),
        panel.display_family()
    );
    // Always synthesized: the chime toggle in Settings applies live.
    let chime_wav = Some(chime::chime_wav());
    let icon = render_brand_icon_rgba(32)?;
    let (tray_tx, tray_rx) = channel::<TrayCommand>();
    let tray = TrayIcon::install(&icon, "Leapa", tray_tx)?;
    println!(
        "tray: icon installed (hwnd=0x{:x}, hicon=0x{:x}) — right-click for the menu",
        tray.hwnd_raw(),
        tray.hicon_raw()
    );

    let hotkey_status = register_hotkeys(&cfg.hotkeys);
    let snapshot = Arc::new(Mutex::new(DaemonSnapshot {
        stats: DaemonStats {
            replay_enabled: cfg.replay_enabled,
            desktop_capture: cfg.desktop_capture,
            game_capture: cfg.game_capture,
            mic_muted: !cfg.mic_on,
            replay_duration_secs: cfg.replay_duration_secs,
            buffer_mode: cfg.buffer_mode,
            fps: 0.0,
            segments: 0,
            buffered_seconds: 0.0,
            buffer_bytes: 0,
            clips_count: 0,
            clips_bytes: 0,
            webview2_children: 0,
            encoder: encoder_label.clone(),
            audio_tracks: Vec::new(),
        },
        clips: Vec::new(),
        settings: serde_json::to_value(&cfg)?,
        hotkey_status: hotkey_status.clone(),
    }));
    let (cmd_tx, cmd_rx) = channel::<IpcCommand>();
    let (evt_tx, evt_rx) = channel::<IpcEvent>();
    let _ipc_thread = ipc::spawn_pipe_server(ipc::PIPE_NAME, snapshot.clone(), cmd_tx, evt_rx);
    println!("ipc: listening on {}", ipc::PIPE_NAME);
    let (bg_tx, bg_rx) = channel::<BgMsg>();
    let segment_frames = ((cfg.fps as f32 * cfg.gop_seconds).round() as u32).max(1);
    let frame_dur_us = 1_000_000i64 / cfg.fps.max(1) as i64;
    let dur_100ns = 10_000_000i64 / cfg.fps.max(1) as i64;

    let out_res = cfg.resolution.map(|(w, h)| Resolution {
        width: w,
        height: h,
    });
    let mut rt = Runtime {
        cfg,
        cfg_path: config_path.to_path_buf(),
        clips_dir,
        segtmp,
        ring,
        enc_cfg,
        out_res,
        encoder_label,
        caps,
        vendor_ev,
        dup,
        monitors,
        tracks,
        n_tracks,
        audio_labels,
        eff_audio_kbps,
        audio_fed,
        mic_muted,
        mic_gain,
        seg_index: 0,
        seg_local: 0,
        enc: None,
        audio_writers: Vec::new(),
        codec_fallback_done: false,
        had_encoder_failure: false,
        last_nv12: None,
        frame_index: 0,
        segment_frames,
        dur_100ns,
        frame_dur_us,
        next_frame_at: Instant::now(),
        fps_window_frames: 0,
        fps_now: 0.0,
        game_detected: false,
        game: None,
        game_checked_at: Instant::now() - Duration::from_secs(1),
        bookmarked: false,
        toast,
        panel,
        _tray: tray,
        chime_wav,
        snapshot,
        evt_tx,
        hotkey_status,
        bg_tx,
        started_at: Instant::now(),
        last_stats: Instant::now(),
        stats_ticks: 0,
        last_quota: Instant::now(),
    };
    if rt.cfg.replay_enabled {
        rt.bootstrap_frame();
        if rt.last_nv12.is_some() {
            println!("capture: first desktop frame acquired (cursor compositing on)");
        } else {
            println!("capture: no desktop frame yet — will retry in the loop");
        }
    }
    let deadline = run_seconds.map(|s| Instant::now() + Duration::from_secs_f32(s.max(0.0)));

    // --- main loop ----------------------------------------------------------
    while RUNNING.load(Ordering::SeqCst) {
        // Hotkey + tray + panel messages (the quick panel itself is polled).
        let mut msg = MSG::default();
        let mut hotkey: Option<i32> = None;
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_HOTKEY {
                    hotkey = Some(msg.wParam.0 as i32);
                } else {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        if let Some(id) = hotkey {
            rt.handle_hotkey(id);
        }
        while let Ok(cmd) = tray_rx.try_recv() {
            rt.handle_tray(cmd);
            if !RUNNING.load(Ordering::SeqCst) {
                break;
            }
        }
        while let Ok(cmd) = cmd_rx.try_recv() {
            rt.handle_ipc(cmd);
        }
        while let Ok(msg) = bg_rx.try_recv() {
            rt.handle_bg(msg);
        }
        if rt.panel.is_visible() {
            let mut cmds: Vec<PanelCommand> = Vec::new();
            rt.panel.poll(&mut |c| cmds.push(c));
            for c in cmds {
                rt.handle_panel(c);
            }
        }
        let _ = rt.toast.pump();

        if let Some(d) = deadline
            && Instant::now() >= d
        {
            println!("run-seconds elapsed — shutting down");
            break;
        }

        if let Err(e) = rt.tick_capture() {
            eprintln!("capture/encode error: {e}");
            let _ = rt.flush_current_segment();
            rt.push_toast(&ToastKind::EncoderWarning(e.to_string()));
            std::thread::sleep(Duration::from_millis(200));
        }

        if rt.last_stats.elapsed() >= Duration::from_secs(1) {
            let dt = rt.last_stats.elapsed().as_secs_f32();
            rt.fps_now = rt.fps_window_frames as f32 / dt.max(0.001);
            rt.fps_window_frames = 0;
            rt.last_stats = Instant::now();
            rt.update_stats(false);
        }
        if rt.last_quota.elapsed() >= Duration::from_secs(30) {
            rt.run_quota();
            rt.last_quota = Instant::now();
        }
        // A bookmark pins the buffered window; never let that grow the ring
        // without bound if the user never saves — release at 2x the byte budget.
        if rt.bookmarked && rt.ring.total_bytes() > rt.cfg.ring_max_bytes().saturating_mul(2) {
            rt.ring.unpin_all();
            rt.bookmarked = false;
            println!("bookmark protection released (buffer cap reached)");
        }
    }

    // --- shutdown ------------------------------------------------------------
    unregister_hotkeys();
    if let Err(e) = rt.flush_current_segment() {
        eprintln!("final segment flush error: {e}");
    }
    for t in rt.tracks.iter_mut() {
        t.stop_and_join();
    }
    rt.update_stats(true);
    let _ = std::fs::remove_dir_all(&rt.segtmp);
    println!("=== leapa-daemon stopped ===");
    Ok(())
}
