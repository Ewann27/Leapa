//! Named-pipe bridge between the Tauri shell and the headless `leapa-daemon`
//! (Slice 4a). The daemon owns capture/encoding and serves newline-delimited
//! JSON on `\\.\pipe\leapa-daemon` (see `app_daemon::ipc`): the first line after
//! attach is `IpcEvent::Snapshot`, then ~1 Hz `IpcEvent::Stats` plus lifecycle
//! events. This module keeps one persistent connection, caches the latest
//! snapshot/stats for the UI (`daemon_state` command) and forwards every event,
//! reconnecting quietly while the daemon is not running.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use core_types::{ClipSummary, DaemonSnapshot, DaemonStats, HotkeyStatus, IpcCommand, IpcEvent};
use serde::Serialize;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Pipes::PeekNamedPipe;

/// Tauri event name the shell emits for every daemon `IpcEvent`.
pub const EVENT_NAME: &str = "leapa://event";

/// Snapshot of the link + daemon state handed to the UI (`daemon_state`).
#[derive(Debug, Clone, Default, Serialize)]
pub struct DaemonState {
    pub connected: bool,
    pub pipe: String,
    pub last_error: Option<String>,
    pub stats: Option<DaemonStats>,
    pub clips: Vec<ClipSummary>,
    pub settings: Option<serde_json::Value>,
    pub hotkey_status: Vec<HotkeyStatus>,
    pub updated_at_ms: u64,
}

struct Inner {
    state: DaemonState,
    writer: Option<File>,
}

/// Shared handle to the daemon link. Cheap to clone behind an `Arc`.
pub struct Bridge {
    inner: Mutex<Inner>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl Bridge {
    pub fn new(pipe: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner {
                state: DaemonState {
                    connected: false,
                    pipe: pipe.into(),
                    last_error: Some("connecting…".into()),
                    ..Default::default()
                },
                writer: None,
            }),
        })
    }

    pub fn pipe_name(&self) -> String {
        self.inner.lock().unwrap().state.pipe.clone()
    }

    /// Latest cached link/daemon state for the UI.
    pub fn state(&self) -> DaemonState {
        self.inner.lock().unwrap().state.clone()
    }

    /// Send one typed command line to the daemon. Returns an error while the
    /// daemon is offline so the UI can show a calm pending/offline state.
    pub fn dispatch(&self, cmd: &IpcCommand) -> Result<(), String> {
        let mut line = serde_json::to_string(cmd).map_err(|e| format!("encode command: {e}"))?;
        line.push('\n');
        let mut inner = self.inner.lock().unwrap();
        let Some(writer) = inner.writer.as_mut() else {
            return Err("daemon offline — start leapa-daemon to connect".into());
        };
        // No FlushFileBuffers here: WriteFile already queues the bytes for the
        // daemon, while File::flush would wait until the peer drains the pipe.
        let res = writer.write_all(line.as_bytes());
        match res {
            Ok(()) => Ok(()),
            Err(e) => {
                inner.writer = None;
                inner.state.connected = false;
                inner.state.last_error = Some(format!("pipe write error: {e}"));
                inner.state.updated_at_ms = now_ms();
                Err(format!("pipe write error: {e}"))
            }
        }
    }

    fn set_online(&self, writer: File) {
        let mut inner = self.inner.lock().unwrap();
        inner.writer = Some(writer);
        inner.state.connected = true;
        inner.state.last_error = None;
        inner.state.updated_at_ms = now_ms();
    }

    fn set_offline(&self, reason: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.writer = None;
        inner.state.connected = false;
        inner.state.last_error = Some(reason.to_string());
        inner.state.updated_at_ms = now_ms();
    }

    fn apply(&self, evt: &IpcEvent) {
        let mut inner = self.inner.lock().unwrap();
        let st = &mut inner.state;
        match evt {
            IpcEvent::Snapshot(snap) => {
                let DaemonSnapshot {
                    stats,
                    clips,
                    settings,
                    hotkey_status,
                } = &**snap;
                st.stats = Some(stats.clone());
                st.clips = clips.clone();
                st.settings = Some(settings.clone());
                st.hotkey_status = hotkey_status.clone();
            }
            IpcEvent::Stats(stats) => st.stats = Some(stats.clone()),
            IpcEvent::ClipSaved(meta) => {
                if let Some(existing) = st.clips.iter_mut().find(|c| c.id == meta.id) {
                    existing.size_bytes = meta.size_bytes;
                    existing.path = meta.file_path.clone();
                } else {
                    st.clips.insert(
                        0,
                        ClipSummary {
                            id: meta.id.clone(),
                            path: meta.file_path.clone(),
                            size_bytes: meta.size_bytes,
                            pinned: false,
                            bookmarked: false,
                            duration_us: meta
                                .range
                                .end_us
                                .saturating_sub(meta.range.start_us)
                                .max(0) as u64,
                            created_unix_ms: meta.created_unix_ms.max(0) as u64,
                            width: meta.encoder.resolution.width,
                            height: meta.encoder.resolution.height,
                            audio_tracks: 0,
                        },
                    );
                }
                if let Some(stats) = st.stats.as_mut() {
                    stats.clips_count = st.clips.len();
                    stats.clips_bytes = st.clips.iter().map(|c| c.size_bytes).sum();
                }
            }
            IpcEvent::Clips(list) => {
                st.clips = list.clone();
                if let Some(stats) = st.stats.as_mut() {
                    stats.clips_count = st.clips.len();
                    stats.clips_bytes = st.clips.iter().map(|c| c.size_bytes).sum();
                }
            }
            _ => {}
        }
        st.updated_at_ms = now_ms();
        // After a clip is saved, immediately ask for the enriched clip list so
        // the cache never lingers on the provisional "0 audio tracks" entry.
        if matches!(evt, IpcEvent::ClipSaved(_))
            && let Some(w) = inner.writer.as_mut()
        {
            let _ = w.write_all(b"\"ListClips\"\n");
        }
    }
}

/// Spawn the reader thread: connects (and reconnects every 700 ms while the
/// daemon is offline), caches every event in `bridge` and calls `on_event` for
/// each `IpcEvent` so the shell can forward it to the webview.
pub fn spawn_reader<F>(bridge: Arc<Bridge>, on_event: F) -> thread::JoinHandle<()>
where
    F: Fn(IpcEvent) + Send + 'static,
{
    thread::spawn(move || {
        let pipe = bridge.pipe_name();
        loop {
            match OpenOptions::new().read(true).write(true).open(&pipe) {
                Ok(mut file) => match file.try_clone() {
                    Ok(writer) => {
                        bridge.set_online(writer);
                        let mut inbuf: Vec<u8> = Vec::new();
                        let mut buf = [0u8; 8192];
                        loop {
                            // Poll for available bytes instead of leaving a blocking
                            // ReadFile pending: a blocked synchronous read on the same
                            // pipe file object would stall dispatch()'s WriteFile too.
                            let mut avail = 0u32;
                            let peeked = unsafe {
                                PeekNamedPipe(
                                    HANDLE(file.as_raw_handle()),
                                    None,
                                    0,
                                    None,
                                    Some(&mut avail),
                                    None,
                                )
                            };
                            if peeked.is_err() {
                                bridge.set_offline("daemon closed the pipe");
                                break;
                            }
                            if avail == 0 {
                                thread::sleep(Duration::from_millis(15));
                                continue;
                            }
                            match file.read(&mut buf) {
                                Ok(0) => {
                                    bridge.set_offline("daemon closed the pipe");
                                    break;
                                }
                                Ok(n) => {
                                    inbuf.extend_from_slice(&buf[..n]);
                                    while let Some(pos) = inbuf.iter().position(|b| *b == b'\n') {
                                        let line: Vec<u8> = inbuf.drain(..=pos).collect();
                                        let text = String::from_utf8_lossy(&line);
                                        let text = text.trim();
                                        if text.is_empty() {
                                            continue;
                                        }
                                        match serde_json::from_str::<IpcEvent>(text) {
                                            Ok(evt) => {
                                                bridge.apply(&evt);
                                                on_event(evt);
                                            }
                                            Err(e) => {
                                                eprintln!("bridge: ignoring malformed event: {e}")
                                            }
                                        }
                                    }
                                }
                                Err(e) => {
                                    bridge.set_offline(&format!("pipe read error: {e}"));
                                    break;
                                }
                            }
                        }
                    }
                    Err(e) => bridge.set_offline(&format!("pipe clone error: {e}")),
                },
                Err(e) => bridge.set_offline(&format!("daemon offline ({e})")),
            }
            thread::sleep(Duration::from_millis(700));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if pred() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn bridge_connects_caches_snapshot_and_dispatches_commands() {
        let pipe = format!(r"\\.\pipe\leapa-shell-test-{}", std::process::id());
        let (cmd_tx, cmd_rx) = mpsc::channel::<IpcCommand>();
        let (evt_tx, evt_rx) = mpsc::channel::<IpcEvent>();
        let stats = DaemonStats {
            replay_enabled: true,
            desktop_capture: true,
            game_capture: false,
            mic_muted: false,
            replay_duration_secs: 12,
            buffer_mode: core_types::BufferMode::Ram,
            fps: 60.0,
            segments: 2,
            buffered_seconds: 4.0,
            buffer_bytes: 1_048_576,
            app_memory_bytes: 0,
            clips_count: 0,
            clips_bytes: 0,
            webview2_children: 0,
            encoder: "AMF (H264)".into(),
            audio_tracks: vec!["MICROPHONE gain 100%".into()],
        };
        let snapshot = core_types::DaemonSnapshot {
            stats,
            clips: Vec::new(),
            settings: serde_json::json!({ "replay_duration_secs": 12 }),
            hotkey_status: vec![core_types::HotkeyStatus {
                action: core_types::HotkeyAction::SaveClip,
                combo: "ctrl+alt+s".into(),
                ok: true,
                detail: String::new(),
            }],
        };
        let shared = Arc::new(Mutex::new(snapshot));
        let _server = app_daemon::ipc::spawn_pipe_server(&pipe, shared, cmd_tx, evt_rx);

        let bridge = Bridge::new(&pipe);
        let (seen_tx, seen_rx) = mpsc::channel::<IpcEvent>();
        let _reader = spawn_reader(bridge.clone(), move |evt| {
            let _ = seen_tx.send(evt);
        });

        // Snapshot arrives as the first line and is cached for the UI.
        let first = seen_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("snapshot event");
        assert!(matches!(first, IpcEvent::Snapshot(_)));
        assert!(wait_until(Duration::from_secs(2), || bridge
            .state()
            .connected));
        let st = bridge.state();
        assert_eq!(st.stats.as_ref().unwrap().encoder, "AMF (H264)");
        assert_eq!(st.stats.as_ref().unwrap().audio_tracks.len(), 1);
        assert_eq!(st.settings.as_ref().unwrap()["replay_duration_secs"], 12);
        assert_eq!(st.hotkey_status.len(), 1);
        assert!(st.hotkey_status[0].ok);

        // UI -> daemon command round-trip.
        bridge.dispatch(&IpcCommand::SaveClip).expect("dispatch");
        let got = cmd_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("daemon got command");
        assert_eq!(got, IpcCommand::SaveClip);

        // daemon -> UI event updates cached state.
        let mut meta_clip = core_types::ClipMetadata {
            id: "clip-1".into(),
            created_unix_ms: 0,
            source_monitor: core_types::MonitorId(0),
            game_exe: None,
            window_title: None,
            range: core_types::TimeRange {
                start_us: 0,
                end_us: 12_000_000,
            },
            encoder: core_types::EncoderConfig {
                vendor: core_types::EncoderVendor::Amf,
                codec: core_types::VideoCodec::H264,
                rate_control: core_types::RateControl::Cbr,
                bitrate_kbps: 20_000,
                fps: 60,
                gop_seconds: 2.0,
                resolution: core_types::Resolution {
                    width: 1920,
                    height: 1080,
                },
            },
            audio: core_types::AudioConfig {
                bitrate_kbps: 128,
                sample_rate: 48_000,
                channels: 2,
            },
            file_path: r"C:\clips\clip-1.mp4".into(),
            size_bytes: 4096,
        };
        meta_clip.id = "clip-1".into();
        let _ = evt_tx.send(IpcEvent::ClipSaved(meta_clip));
        assert!(wait_until(Duration::from_secs(2), || bridge
            .state()
            .clips
            .len()
            == 1));
        let st = bridge.state();
        assert_eq!(st.clips[0].id, "clip-1");
        assert_eq!(st.stats.as_ref().unwrap().clips_count, 1);
        assert_eq!(st.stats.as_ref().unwrap().clips_bytes, 4096);
    }
}
