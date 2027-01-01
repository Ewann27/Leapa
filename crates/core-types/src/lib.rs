//! # core-types
//! Normalized, backend-agnostic data contracts shared across every crate and the
//! Tauri IPC boundary. Nothing here touches the OS — keep it pure so it can be
//! unit-tested and reused by the UI DTO layer.

use serde::{Deserialize, Serialize};

/// A monitor / display identifier resolved by `os-win` enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MonitorId(pub u32);

/// Which OS capture API a frame stream uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaptureBackend {
    /// Windows Graphics Capture (Win10 2004+/Win11). Has a capture border on 19045.
    Wgc,
    /// DXGI Desktop Duplication (`IDXGIOutputDuplication`). Default on Win10 19045.
    Dxgi,
}

impl CaptureBackend {
    /// Recommended default for a given Windows build number (e.g. 19045).
    pub fn default_for_build(build: u32) -> Self {
        // WGC's yellow capture border cannot be hidden before Win11; prefer DXGI there.
        if build >= 22000 {
            Self::Wgc
        } else {
            Self::Dxgi
        }
    }
}

/// Hardware encoder codec selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodec {
    H264,
    Hevc,
    Av1,
}

/// Which hardware encoder to prefer; `Auto` probes NVENC -> AMF -> QSV.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum EncoderVendor {
    #[default]
    Auto,
    Nvenc,
    Amf,
    Qsv,
    /// Software Media Foundation H.264 fallback.
    Software,
}

/// Bitrate control strategy for live encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RateControl {
    Cbr,
    Vbr,
    Cq,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolution {
    pub width: u32,
    pub height: u32,
}

/// Video encoding parameters handed to `encoder-mft`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EncoderConfig {
    pub codec: VideoCodec,
    pub vendor: EncoderVendor,
    pub rate_control: RateControl,
    pub bitrate_kbps: u32,
    pub fps: u32,
    pub gop_seconds: f32,
    pub resolution: Resolution,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            codec: VideoCodec::H264,
            vendor: EncoderVendor::Auto,
            rate_control: RateControl::Cbr,
            bitrate_kbps: 8_000,
            fps: 60,
            gop_seconds: 2.0,
            resolution: Resolution {
                width: 1920,
                height: 1080,
            },
        }
    }
}

/// Canonical internal audio format. Everything is normalized to this before encode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioConfig {
    pub sample_rate: u32,
    pub channels: u16,
    pub bitrate_kbps: u32,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            channels: 2,
            bitrate_kbps: 192,
        }
    }
}

/// A bookmark / clip window inside the replay ring buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeRange {
    /// Mono-time origin in microseconds.
    pub start_us: i64,
    pub end_us: i64,
}

impl TimeRange {
    pub fn duration_us(&self) -> i64 {
        (self.end_us - self.start_us).max(0)
    }
}

/// Metadata persisted alongside every saved clip.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipMetadata {
    pub id: String,
    pub created_unix_ms: i64,
    pub source_monitor: MonitorId,
    pub game_exe: Option<String>,
    pub window_title: Option<String>,
    pub range: TimeRange,
    pub encoder: EncoderConfig,
    pub audio: AudioConfig,
    pub file_path: String,
    pub size_bytes: u64,
}

/// Where the replay ring buffer keeps its data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BufferMode {
    Ram,
    Disk,
    Hybrid,
}

/// Typed commands the UI sends to the daemon (Tauri IPC or the named-pipe
/// channel exposed by `app-daemon::ipc` for the lazy-created editor UI).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum IpcCommand {
    StartBuffer {
        monitor: MonitorId,
        mode: BufferMode,
    },
    StopBuffer,
    SaveBookmark {
        seconds_before: u32,
        seconds_after: u32,
    },
    ExportClip {
        clip_id: String,
        preset: ExportPreset,
    },
    SetHotkey {
        action: HotkeyAction,
        combo: String,
    },
    /// Save the current replay buffer as a clip right now.
    SaveClip,
    /// Pause / resume buffering (Replay On/Off).
    SetReplayEnabled {
        enabled: bool,
    },
    SetDesktopCapture {
        enabled: bool,
    },
    SetGameCapture {
        enabled: bool,
    },
    /// `true` = mute the microphone.
    SetMicMuted {
        muted: bool,
    },
    /// Replay ring length in seconds (10..=600).
    SetReplayDuration {
        seconds: u32,
    },
    /// Live buffer-mode switch (applies to segments pushed afterwards).
    SetBufferMode {
        mode: BufferMode,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExportPreset {
    Original,
    DiscordCompress, // <= 20 MB, 2-pass target
    Trimmed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HotkeyAction {
    SaveClip,
    DropBookmark,
    ToggleRecording,
    ToggleMic,
    QuickPanel,
    ToggleOverlay,
}

/// Events the daemon emits to the UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum IpcEvent {
    BufferState {
        recording: bool,
        seconds_buffered: u32,
    },
    ClipSaved(ClipMetadata),
    GameDetected {
        exe: String,
        title: String,
    },
    EncoderFallback {
        from: EncoderVendor,
        to: EncoderVendor,
        reason: String,
    },
    Error {
        code: String,
        message: String,
    },
    /// Live statistics pushed roughly once per second.
    Stats(DaemonStats),
    /// Full state sent as the first line after a UI client attaches.
    Snapshot(Box<DaemonSnapshot>),
}

/// Live daemon statistics (Slice 3c).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonStats {
    pub replay_enabled: bool,
    pub desktop_capture: bool,
    pub game_capture: bool,
    pub mic_muted: bool,
    pub replay_duration_secs: u32,
    pub buffer_mode: BufferMode,
    pub fps: f32,
    pub segments: usize,
    pub buffered_seconds: f32,
    pub buffer_bytes: u64,
    pub clips_count: usize,
    pub clips_bytes: u64,
    pub webview2_children: u32,
    pub encoder: String,
    /// Labels of the active audio capture tracks (apps + microphone).
    pub audio_tracks: Vec<String>,
}

/// One saved clip as listed in the UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipSummary {
    pub id: String,
    pub path: String,
    pub size_bytes: u64,
    pub pinned: bool,
}

/// State snapshot sent to a UI client right after it attaches.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonSnapshot {
    pub stats: DaemonStats,
    pub clips: Vec<ClipSummary>,
    /// Serialized daemon config (`config.json` contents).
    pub settings: serde_json::Value,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_default_for_build() {
        assert_eq!(
            CaptureBackend::default_for_build(19045),
            CaptureBackend::Dxgi
        );
        assert_eq!(
            CaptureBackend::default_for_build(22631),
            CaptureBackend::Wgc
        );
    }

    #[test]
    fn time_range_never_negative() {
        let r = TimeRange {
            start_us: 100,
            end_us: 50,
        };
        assert_eq!(r.duration_us(), 0);
    }
}
