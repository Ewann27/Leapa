//! Persistent daemon configuration (`config.json`, Slice 3c).
//!
//! Every field has a serde default, so older/partial config files load cleanly;
//! values are clamped to safe ranges by [`Config::sanitized`].

use std::path::{Path, PathBuf};

use core_types::{BufferMode, VideoCodec};
use overlay_win32::ToastPlacement;
use serde::{Deserialize, Serialize};

pub const CONFIG_VERSION: u32 = 1;
pub const MIN_REPLAY_SECS: u32 = 10;
pub const MAX_REPLAY_SECS: u32 = 600;
pub const DEFAULT_THEME_ID: &str = "obsidian-violet";

/// Sensible default for 1080p60: 12 Mbps (about 135 MB for a 90 s window).
pub const DEFAULT_BITRATE_KBPS: u32 = 12_000;

/// Fresh-install clips folder: `%USERPROFILE%\Videos\Leapa` (never a random
/// folder under the app config dir). Falls back to a relative folder only when
/// the profile env var is missing.
pub fn default_clips_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(|p| PathBuf::from(p).join("Videos").join("Leapa"))
        .unwrap_or_else(|| PathBuf::from("leapa-clips"))
}
/// The four brand themes from assets/brand/Themes.dc.html.
pub const THEME_IDS: [&str; 4] = [
    "obsidian-violet",
    "midnight-slate",
    "graphite-amber",
    "minimal-daylight",
];
/// Audio bitrates Media Foundation AAC-LC stereo actually accepts.
pub const AAC_BITRATES: [u32; 4] = [96, 128, 160, 192];

/// Snap a requested AAC bitrate strictly to 96 / 128 / 160 / 192 kbps.
pub fn snap_aac_bitrate(kbps: u32) -> u32 {
    nearest_supported_aac_bitrate(kbps).0.clamp(96, 192)
}

/// Snap to the nearest value in 96/128/160/192 (ties go up).
fn nearest_supported_aac_bitrate(kbps: u32) -> (u32, bool) {
    let mut best = AAC_BITRATES[0];
    let mut best_dist = u32::MAX;
    for &b in &AAC_BITRATES {
        let d = b.abs_diff(kbps);
        if d < best_dist || (d == best_dist && b > best) {
            best = b;
            best_dist = d;
        }
    }
    (best, best != kbps)
}

pub fn is_theme_id(id: &str) -> bool {
    THEME_IDS.contains(&id)
}

/// Global hotkey combos (RegisterHotKey syntax, e.g. `ctrl+alt+s`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    pub save_clip: String,
    pub bookmark: String,
    pub toggle_replay: String,
    pub toggle_mic: String,
    pub quick_panel: String,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            save_clip: "ctrl+alt+s".into(),
            bookmark: "ctrl+alt+b".into(),
            toggle_replay: "ctrl+alt+r".into(),
            toggle_mic: "ctrl+alt+m".into(),
            quick_panel: "ctrl+alt+q".into(),
        }
    }
}

/// Persistent daemon configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    /// Replay ring length in seconds (10..=600).
    pub replay_duration_secs: u32,
    /// Replay On/Off (buffering paused when false).
    pub replay_enabled: bool,
    pub desktop_capture: bool,
    pub game_capture: bool,
    /// Monitor index for capture.
    pub monitor: usize,
    /// `None` = native resolution, else `(width, height)`.
    pub resolution: Option<(u32, u32)>,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub codec: VideoCodec,
    pub gop_seconds: f32,
    pub buffer_mode: BufferMode,
    /// Hybrid-mode RAM cap in MiB.
    pub ram_cap_mb: u32,
    /// Folder for saved clips (absolute, or relative to the config file).
    pub clips_dir: PathBuf,
    /// Folder for temporary segment files (absolute, or relative to the config file).
    pub temp_dir: PathBuf,
    /// Hard disk quota for the clips folder in GiB.
    pub quota_gb: f64,
    /// Microphone enabled (false = muted). Gain is a percentage 0..=200.
    pub mic_on: bool,
    pub mic_gain_pct: f32,
    pub audio_bitrate_kbps: u32,
    pub hotkeys: Hotkeys,
    pub toast_placement: ToastPlacement,
    pub theme_id: String,
    /// Clip ids (file names) protected from the storage quota cleaner.
    pub pinned_clips: Vec<String>,
    /// Clip ids that were saved while a bookmark was pending.
    pub bookmarked_clips: Vec<String>,
    /// HKCU Run entry present (starts the daemon minimized in the tray).
    pub start_with_windows: bool,
    /// Optional soft confirmation chime on clip save (Exclusive Fullscreen users).
    pub chime_on_save: bool,
    /// Composite the mouse cursor into captured frames.
    pub capture_cursor: bool,
    /// Preferred output (render) device id; empty = system default.
    pub output_device_id: String,
    /// Capture audio from every other app as well (false = mic only).
    pub include_other_apps: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            replay_duration_secs: 30,
            replay_enabled: true,
            desktop_capture: true,
            game_capture: true,
            monitor: 0,
            resolution: None,
            fps: 30,
            bitrate_kbps: DEFAULT_BITRATE_KBPS,
            codec: VideoCodec::H264,
            gop_seconds: 2.0,
            buffer_mode: BufferMode::Ram,
            ram_cap_mb: 256,
            clips_dir: default_clips_dir(),
            temp_dir: PathBuf::from("leapa-tmp"),
            quota_gb: 20.0,
            mic_on: true,
            mic_gain_pct: 100.0,
            audio_bitrate_kbps: 192,
            hotkeys: Hotkeys::default(),
            toast_placement: ToastPlacement::default(),
            theme_id: DEFAULT_THEME_ID.to_string(),
            pinned_clips: Vec::new(),
            bookmarked_clips: Vec::new(),
            start_with_windows: false,
            chime_on_save: false,
            capture_cursor: true,
            output_device_id: String::new(),
            include_other_apps: true,
        }
    }
}

impl Config {
    /// Load `path` (missing/invalid file → defaults), clamped via [`sanitized`](Self::sanitized).
    pub fn load(path: &Path) -> Config {
        match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Config>(&text) {
                Ok(c) => c.sanitized(),
                Err(_) => Config::default(),
            },
            Err(_) => Config::default(),
        }
    }

    /// Write pretty JSON (creates parent directories).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(path, json)
    }

    /// Clamp every value into its valid range (used after load and before save).
    pub fn sanitized(mut self) -> Self {
        self.version = CONFIG_VERSION;
        self.replay_duration_secs = self
            .replay_duration_secs
            .clamp(MIN_REPLAY_SECS, MAX_REPLAY_SECS);
        self.fps = self.fps.clamp(1, 240);
        self.bitrate_kbps = self.bitrate_kbps.clamp(1_000, 80_000);
        if !(self.gop_seconds.is_finite() && self.gop_seconds > 0.0 && self.gop_seconds <= 10.0) {
            self.gop_seconds = 2.0;
        }
        self.ram_cap_mb = self.ram_cap_mb.clamp(16, 65_536);
        if !self.quota_gb.is_finite() || self.quota_gb < 0.0 {
            self.quota_gb = 0.0;
        }
        if !self.mic_gain_pct.is_finite() {
            self.mic_gain_pct = 100.0;
        }
        self.mic_gain_pct = self.mic_gain_pct.clamp(0.0, 200.0);
        self.audio_bitrate_kbps = snap_aac_bitrate(self.audio_bitrate_kbps);
        self.monitor = self.monitor.min(15);
        self.fps = self.fps.clamp(1, 240);
        if let Some((w, h)) = self.resolution
            && (w == 0 || h == 0)
        {
            self.resolution = None;
        }
        self.theme_id = self.theme_id.trim().to_ascii_lowercase();
        if !is_theme_id(&self.theme_id) {
            self.theme_id = DEFAULT_THEME_ID.to_string();
        }
        if self.clips_dir.as_os_str().is_empty() {
            self.clips_dir = default_clips_dir();
        }
        if self.temp_dir.as_os_str().is_empty() {
            self.temp_dir = PathBuf::from("leapa-tmp");
        }
        // Drop duplicate ids while keeping order.
        let mut seen = std::collections::HashSet::new();
        self.pinned_clips.retain(|id| seen.insert(id.clone()));
        let mut seen_bm = std::collections::HashSet::new();
        self.bookmarked_clips
            .retain(|id| seen_bm.insert(id.clone()));
        self
    }

    /// Hard quota in bytes (`quota_gb` GiB).
    pub fn quota_bytes(&self) -> u64 {
        (self.quota_gb.max(0.0) * 1024.0 * 1024.0 * 1024.0) as u64
    }

    /// Resolve a possibly-relative directory against the config file's folder.
    pub fn resolve_dir(config_path: &Path, dir: &Path) -> PathBuf {
        if dir.is_absolute() {
            dir.to_path_buf()
        } else {
            config_path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .join(dir)
        }
    }

    /// Ring byte budget derived from bitrate + window.
    pub fn ring_max_bytes(&self) -> usize {
        let headroom =
            (self.bitrate_kbps as usize * 1000 / 8) * self.replay_duration_secs as usize * 2;
        headroom.max(64 * 1024 * 1024)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_roundtrip_json() {
        let c = Config::default();
        let json = serde_json::to_string(&c).unwrap();
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back, c);
        assert_eq!(c.replay_duration_secs, 30);
        assert_eq!(c.bitrate_kbps, 12_000);
        assert!(default_clips_dir().ends_with(r"Videos\Leapa"));
        assert_eq!(c.buffer_mode, BufferMode::Ram);
        assert_eq!(c.codec, VideoCodec::H264);
        assert_eq!(c.hotkeys.save_clip, "ctrl+alt+s");
        assert_eq!(c.hotkeys.quick_panel, "ctrl+alt+q");
        assert_eq!(
            c.toast_placement.anchor,
            overlay_win32::ToastAnchor::TopRight
        );
        assert_eq!(c.theme_id, "obsidian-violet");
        assert_eq!(c.quota_bytes(), 20 * 1024 * 1024 * 1024);
    }

    #[test]
    fn partial_json_fills_defaults_and_sanitizes() {
        let c: Config = serde_json::from_str(
            r#"{"replay_duration_secs":5,"fps":999,"quota_gb":-3,"mic_gain_pct":500}"#,
        )
        .unwrap();
        let c = c.sanitized();
        assert_eq!(c.replay_duration_secs, MIN_REPLAY_SECS);
        assert_eq!(c.fps, 240);
        assert_eq!(c.quota_gb, 0.0);
        assert_eq!(c.mic_gain_pct, 200.0);
        // untouched fields take defaults
        assert!(c.desktop_capture && c.game_capture && c.mic_on);
        assert_eq!(c.hotkeys.bookmark, "ctrl+alt+b");
        assert_eq!(c.audio_bitrate_kbps, 192);
        let big: Config = serde_json::from_str(r#"{"replay_duration_secs":9999}"#).unwrap();
        assert_eq!(big.sanitized().replay_duration_secs, MAX_REPLAY_SECS);
    }

    #[test]
    fn aac_bitrate_snaps_to_mf_values_and_theme_ids_validate() {
        assert_eq!(snap_aac_bitrate(90), 96);
        assert_eq!(snap_aac_bitrate(100), 96);
        assert_eq!(snap_aac_bitrate(144), 160); // tie goes up
        assert_eq!(snap_aac_bitrate(150), 160);
        assert_eq!(snap_aac_bitrate(180), 192);
        assert_eq!(snap_aac_bitrate(256), 192);
        let c: Config = serde_json::from_str(
            r#"{"audio_bitrate_kbps":100,"theme_id":"Midnight-Slate","capture_cursor":false}"#,
        )
        .unwrap();
        let c = c.sanitized();
        assert_eq!(c.audio_bitrate_kbps, 96);
        assert_eq!(c.theme_id, "midnight-slate");
        assert!(!c.capture_cursor);
        let bad: Config = serde_json::from_str(r#"{"theme_id":"neon-pink"}"#).unwrap();
        assert_eq!(bad.sanitized().theme_id, DEFAULT_THEME_ID);
        // New Slice 4b fields default safely for old config files.
        let old: Config = serde_json::from_str(r#"{"replay_duration_secs":30}"#).unwrap();
        assert!(old.capture_cursor && old.include_other_apps);
        assert_eq!(old.output_device_id, "");
    }

    #[test]
    fn save_and_load_file_roundtrip_and_resolve_dir() {
        let dir = std::env::temp_dir().join("leapa_config_test");
        let path = dir.join("config.json");
        let c = Config {
            replay_duration_secs: 120,
            pinned_clips: vec!["a.mp4".into(), "a.mp4".into(), "b.mp4".into()],
            ..Config::default()
        };
        c.sanitized().save(&path).unwrap();
        let back = Config::load(&path);
        assert_eq!(back.replay_duration_secs, 120);
        assert_eq!(
            back.pinned_clips,
            vec!["a.mp4".to_string(), "b.mp4".to_string()]
        );
        assert_eq!(
            Config::resolve_dir(&path, Path::new("clips")),
            dir.join("clips")
        );
        assert_eq!(
            Config::resolve_dir(&path, Path::new("D:\\abs\\clips")),
            PathBuf::from("D:\\abs\\clips")
        );
        // missing file -> defaults
        assert_eq!(Config::load(&dir.join("missing.json")), Config::default());
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }
}
