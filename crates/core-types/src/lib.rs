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
        trim: Option<TrimRange>,
        crop: Option<CropRect>,
        /// Output aspect constraint, e.g. `(16, 9)` turns a 21:9 selection into
        /// a true 16:9 center crop.
        target_aspect: Option<(u32, u32)>,
        audio: Vec<AudioTrackMix>,
        target: ExportTarget,
    },
    /// Cancel the running export of `clip_id` (kills ffmpeg, removes partials).
    CancelExport {
        clip_id: String,
    },
    /// Add/remove the per-user HKCU Run entry (starts the daemon minimized in
    /// the tray at sign-in, no admin required).
    SetStartWithWindows {
        enabled: bool,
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
    /// Capture monitor index (applies on next restart).
    SetMonitor {
        monitor: u32,
    },
    /// Output resolution; `width == 0` = native monitor resolution.
    SetResolution {
        width: u32,
        height: u32,
    },
    /// Capture/encode frame rate (applies on next restart).
    SetFps {
        fps: u32,
    },
    /// Video bitrate in kbps, 2_000..=80_000 (applies on next restart).
    SetBitrate {
        kbps: u32,
    },
    /// Video codec (rejected with `Error{code:"codec_unsupported"}` if the GPU
    /// has no hardware encoder for it).
    SetCodec {
        codec: VideoCodec,
    },
    /// Composite the mouse cursor into captured frames (live).
    SetCaptureCursor {
        enabled: bool,
    },
    /// Hybrid/disk RAM cap in MiB (applies on next restart).
    SetRamCap {
        mb: u32,
    },
    /// Clips-folder quota in GiB (live; the cleaner runs immediately).
    SetQuotaGb {
        gb: f64,
    },
    /// Open the native folder picker for the clips or temp folder.
    PickFolder {
        kind: FolderKind,
    },
    /// Microphone gain percentage 0..=200 (live).
    SetMicGain {
        pct: f32,
    },
    /// Preferred output (render) device id; empty = system default.
    SetOutputDevice {
        id: String,
    },
    /// AAC bitrate requested in kbps; snapped to 96/128/160/192 (next segment).
    SetAudioBitrate {
        kbps: u32,
    },
    /// Capture audio from every other app too (applies on next restart).
    SetIncludeOtherApps {
        enabled: bool,
    },
    /// Soft confirmation chime on clip save (live).
    SetChimeOnSave {
        enabled: bool,
    },
    /// Enumerate live audio sessions; replies `IpcEvent::AudioSessions`.
    ListAudioSessions,
    /// Enumerate active output (render) devices; replies `IpcEvent::OutputDevices`.
    ListOutputDevices,
    /// Launch the overlay-win32 toast position picker; replies
    /// `IpcEvent::ToastPlacementPicked` when the user confirms or cancels.
    PickToastPosition,
    /// UI theme id (`obsidian-violet` / `midnight-slate` / `graphite-amber` /
    /// `minimal-daylight`); persisted to config.json.
    SetTheme {
        theme_id: String,
    },
    /// Enumerate saved clips with duration / size / audio-track count.
    ListClips,
    /// Protect (`pinned: true`) or release a clip from the quota cleaner
    /// (persisted in `config.pinned_clips`).
    PinClip {
        clip_id: String,
        pinned: bool,
    },
    /// Delete one clip file from the clips folder (clip id = file name only).
    DeleteClip {
        clip_id: String,
    },
    /// Open Explorer at the clips folder, or with the clip selected.
    OpenClipFolder {
        clip_id: Option<String>,
    },
    /// Probe the MP4 structure: video size/duration + every `mp4a` track.
    GetClipTracks {
        clip_id: String,
    },
}

/// Trim range of a clip in microseconds from the clip start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrimRange {
    pub start_us: i64,
    pub end_us: i64,
}

/// Crop rectangle in source pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Per-audio-track mix instruction (index = 0-based audio track order).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioTrackMix {
    pub index: u32,
    pub muted: bool,
    pub solo: bool,
    pub gain_pct: f32,
}

/// Export target preset (Slice 4c payload; Phase 5 executes it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ExportTarget {
    /// Discord limit with headroom: targets 19.0 MiB.
    Discord20,
    TenMb,
    FiftyMb,
    HundredMb,
    Original,
    SmartTrim,
    Custom {
        mb: f64,
    },
}

/// One recorded `mp4a` audio track of a saved clip.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipAudioTrack {
    pub index: u32,
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub duration_ms: u64,
    pub bytes: u64,
}

/// Which folder a `PickFolder` dialog edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FolderKind {
    Clips,
    Temp,
}

/// One live WASAPI audio session as listed in the Settings dashboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSessionInfo {
    pub name: String,
    pub process_name: String,
    pub pid: u32,
    pub root_pid: u32,
    pub is_system_sounds: bool,
}

/// One active render endpoint (output device).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// Hardware encoder capabilities as advertised by the GPU (`MFTEnumEx`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncoderCapsDto {
    pub h264: bool,
    pub hevc: bool,
    pub av1: bool,
    pub any_hardware: bool,
}

/// Result of trying to register one global hotkey (conflict = not registered).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyStatus {
    pub action: HotkeyAction,
    pub combo: String,
    pub ok: bool,
    pub detail: String,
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
    /// Reply to `ListAudioSessions`.
    AudioSessions(Vec<AudioSessionInfo>),
    /// Reply to `ListOutputDevices`.
    OutputDevices(Vec<OutputDeviceInfo>),
    /// Reply to `PickFolder` (`path: None` = cancelled).
    FolderPicked {
        kind: FolderKind,
        path: Option<String>,
    },
    /// Reply to `PickToastPosition`.
    ToastPlacementPicked {
        confirmed: bool,
        anchor: String,
    },
    /// Reply to `ListClips`.
    Clips(Vec<ClipSummary>),
    /// Reply to `GetClipTracks`.
    ClipTracks {
        clip_id: String,
        duration_us: u64,
        width: u32,
        height: u32,
        tracks: Vec<ClipAudioTrack>,
    },
    /// Reply after a clip was removed with `DeleteClip`.
    ClipDeleted {
        clip_id: String,
    },
    /// Reply to the typed `ExportClip` command (export accepted, ffmpeg starting).
    ExportPlanned {
        clip_id: String,
        target_label: String,
        video_kbps: u32,
        note: String,
    },
    /// Live export progress (percent 0..=100 overall).
    ExportProgress {
        clip_id: String,
        percent: f32,
        stage: String,
        detail: String,
    },
    /// Export finished: the file is on disk and listed in the Library.
    ExportFinished {
        clip_id: String,
        output_path: String,
        size_bytes: u64,
        video_kbps: u32,
        audio_kbps: u32,
        passes: u32,
        mode: String,
        over_cap: bool,
        target_label: String,
    },
    ExportFailed {
        clip_id: String,
        message: String,
    },
    ExportCanceled {
        clip_id: String,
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
    /// Process working set of the daemon (app + code + RAM replay ring).
    #[serde(default)]
    pub app_memory_bytes: u64,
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
    /// Saved while a bookmark was pending (clip saved from a bookmark).
    #[serde(default)]
    pub bookmarked: bool,
    #[serde(default)]
    pub duration_us: u64,
    #[serde(default)]
    pub created_unix_ms: u64,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub audio_tracks: u32,
}

/// State snapshot sent to a UI client right after it attaches.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonSnapshot {
    pub stats: DaemonStats,
    pub clips: Vec<ClipSummary>,
    /// Serialized daemon config (`config.json` contents).
    pub settings: serde_json::Value,
    /// Current registration result of each global hotkey (conflicts included).
    pub hotkey_status: Vec<HotkeyStatus>,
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
