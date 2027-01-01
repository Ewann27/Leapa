//! Pure model + layout + hit-testing for the quick-settings panel (Slice 3b).
//! No Win32 calls here; everything is unit-tested.

use core_types::BufferMode;
use serde::{Deserialize, Serialize};

/// Brand copy for the panel footer.
pub const FOOTER_NOTE: &str = "Works in Borderless Windowed.";
/// Brand name shown in the panel header (Sora 600 when installed).
pub const PANEL_TITLE: &str = "Leapa";

/// Replay ring duration choices (10 s .. 10 min).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ReplayDuration {
    Sec10,
    #[default]
    Sec30,
    Sec60,
    Min2,
    Min5,
    Min10,
}

impl ReplayDuration {
    /// Display order in the segmented control.
    pub const ALL: [ReplayDuration; 6] = [
        ReplayDuration::Sec10,
        ReplayDuration::Sec30,
        ReplayDuration::Sec60,
        ReplayDuration::Min2,
        ReplayDuration::Min5,
        ReplayDuration::Min10,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ReplayDuration::Sec10 => "10s",
            ReplayDuration::Sec30 => "30s",
            ReplayDuration::Sec60 => "60s",
            ReplayDuration::Min2 => "2m",
            ReplayDuration::Min5 => "5m",
            ReplayDuration::Min10 => "10m",
        }
    }

    pub fn seconds(self) -> u32 {
        match self {
            ReplayDuration::Sec10 => 10,
            ReplayDuration::Sec30 => 30,
            ReplayDuration::Sec60 => 60,
            ReplayDuration::Min2 => 120,
            ReplayDuration::Min5 => 300,
            ReplayDuration::Min10 => 600,
        }
    }

    /// Nearest preset for a duration in seconds (e.g. from config).
    pub fn from_seconds(seconds: u32) -> ReplayDuration {
        ReplayDuration::ALL
            .iter()
            .copied()
            .min_by_key(|d| d.seconds().abs_diff(seconds))
            .unwrap_or_default()
    }
}

/// Buffer mode choices in display order.
pub const BUFFER_MODES: [BufferMode; 3] = [BufferMode::Ram, BufferMode::Disk, BufferMode::Hybrid];

pub fn buffer_label(mode: BufferMode) -> &'static str {
    match mode {
        BufferMode::Ram => "RAM",
        BufferMode::Disk => "Disk",
        BufferMode::Hybrid => "Hybrid",
    }
}

/// Current daemon state shown by the panel (the panel renders what the daemon
/// tells it; clicking a control optimistically flips its local copy and emits
/// the matching [`PanelCommand`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelState {
    pub replay_enabled: bool,
    pub desktop_capture: bool,
    pub game_capture: bool,
    /// `true` = microphone muted (toggle off).
    pub mic_muted: bool,
    pub replay_duration: ReplayDuration,
    pub buffer_mode: BufferMode,
}

impl Default for PanelState {
    fn default() -> Self {
        Self {
            replay_enabled: true,
            desktop_capture: true,
            game_capture: true,
            mic_muted: false,
            replay_duration: ReplayDuration::Sec30,
            buffer_mode: BufferMode::Ram,
        }
    }
}

/// Typed command emitted when the user changes a control. `app-daemon`
/// (Slice 3c) maps these onto capture/audio/buffer/replay state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelCommand {
    SetReplayEnabled(bool),
    SetDesktopCapture(bool),
    SetGameCapture(bool),
    /// `true` = mute the microphone, `false` = unmute.
    SetMicMuted(bool),
    SetReplayDuration(ReplayDuration),
    SetBufferMode(BufferMode),
    /// User dismissed the panel (close button, Esc, or outside click).
    CloseRequested,
}

/// Clickable controls of the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelControl {
    Close,
    ReplayToggle,
    DesktopToggle,
    GameToggle,
    MicToggle,
    Duration(ReplayDuration),
    Buffer(BufferMode),
}

/// Apply a click on `control` to `state` (optimistic local update), returning
/// the new state and the command to send to the daemon (`None` when the click
/// changes nothing, e.g. re-selecting the current duration).
pub fn apply_control(
    state: &PanelState,
    control: PanelControl,
) -> (PanelState, Option<PanelCommand>) {
    let mut s = state.clone();
    let cmd = match control {
        PanelControl::Close => PanelCommand::CloseRequested,
        PanelControl::ReplayToggle => {
            s.replay_enabled = !s.replay_enabled;
            PanelCommand::SetReplayEnabled(s.replay_enabled)
        }
        PanelControl::DesktopToggle => {
            s.desktop_capture = !s.desktop_capture;
            PanelCommand::SetDesktopCapture(s.desktop_capture)
        }
        PanelControl::GameToggle => {
            s.game_capture = !s.game_capture;
            PanelCommand::SetGameCapture(s.game_capture)
        }
        PanelControl::MicToggle => {
            s.mic_muted = !s.mic_muted;
            PanelCommand::SetMicMuted(s.mic_muted)
        }
        PanelControl::Duration(d) => {
            if s.replay_duration == d {
                return (s, None);
            }
            s.replay_duration = d;
            PanelCommand::SetReplayDuration(d)
        }
        PanelControl::Buffer(m) => {
            if s.buffer_mode == m {
                return (s, None);
            }
            s.buffer_mode = m;
            PanelCommand::SetBufferMode(m)
        }
    };
    (s, Some(cmd))
}

// --- geometry (logical px at 100 % DPI, scaled by dpi scale) ----------------

/// Axis-aligned float rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl FRect {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }
}

// Logical layout constants (100 % DPI).
pub const LOGICAL_WIDTH: f32 = 336.0;
pub const LOGICAL_HEIGHT: f32 = 412.0;
pub const LOGICAL_PAD: f32 = 16.0;
const HEADER_Y: f32 = 16.0;
const CLOSE_SIZE: f32 = 28.0;
const DIVIDER1_Y: f32 = 54.0;
const ROW_X: f32 = 10.0;
const ROW_W: f32 = LOGICAL_WIDTH - 2.0 * ROW_X;
const ROW_H: f32 = 34.0;
const ROW_H_SMALL: f32 = 32.0;
const REPLAY_ROW_Y: f32 = 64.0;
const CAPTURE_LABEL_Y: f32 = 104.0;
const DESKTOP_ROW_Y: f32 = 124.0;
const GAME_ROW_Y: f32 = 160.0;
const MIC_ROW_Y: f32 = 198.0;
const DURATION_LABEL_Y: f32 = 242.0;
const DURATION_SEG_Y: f32 = 264.0;
const BUFFER_LABEL_Y: f32 = 306.0;
const BUFFER_SEG_Y: f32 = 328.0;
const SEG_H: f32 = 30.0;
const SEG_X: f32 = LOGICAL_PAD;
const SEG_W: f32 = LOGICAL_WIDTH - 2.0 * LOGICAL_PAD;
const SEG_GAP: f32 = 4.0;
const FOOTER_DIV_Y: f32 = 372.0;
const FOOTER_Y: f32 = 382.0;
const SWITCH_W: f32 = 40.0;
const SWITCH_H: f32 = 22.0;
/// Text sizes (logical px) shared by renderer and layout users.
pub const TITLE_SIZE: f32 = 18.0;
pub const LABEL_SIZE: f32 = 14.0;
pub const SMALL_SIZE: f32 = 12.0;

/// Resolved physical-pixel geometry for one DPI `scale`.
#[derive(Debug, Clone, PartialEq)]
pub struct PanelLayout {
    pub scale: f32,
    pub width: f32,
    pub height: f32,
    pub title_pos: (f32, f32),
    pub close: FRect,
    pub divider_header: FRect,
    pub replay_row: FRect,
    pub replay_switch: FRect,
    pub capture_label: (f32, f32),
    pub desktop_row: FRect,
    pub desktop_switch: FRect,
    pub game_row: FRect,
    pub game_switch: FRect,
    pub mic_row: FRect,
    pub mic_switch: FRect,
    pub duration_label: (f32, f32),
    pub duration_seg: FRect,
    pub duration_cells: [FRect; 6],
    pub buffer_label: (f32, f32),
    pub buffer_seg: FRect,
    pub buffer_cells: [FRect; 3],
    pub footer_divider: FRect,
    pub footer_center: (f32, f32),
    pub switch_size: (f32, f32),
}

impl PanelLayout {
    /// Clickable control under panel-local point `(x, y)` (physical px relative
    /// to the panel's top-left), or `None` for labels / gaps / background.
    pub fn control_at(&self, x: f32, y: f32) -> Option<PanelControl> {
        if self.close.contains(x, y) {
            return Some(PanelControl::Close);
        }
        if self.replay_row.contains(x, y) {
            return Some(PanelControl::ReplayToggle);
        }
        if self.desktop_row.contains(x, y) {
            return Some(PanelControl::DesktopToggle);
        }
        if self.game_row.contains(x, y) {
            return Some(PanelControl::GameToggle);
        }
        if self.mic_row.contains(x, y) {
            return Some(PanelControl::MicToggle);
        }
        for (i, cell) in self.duration_cells.iter().enumerate() {
            if cell.contains(x, y) {
                return Some(PanelControl::Duration(ReplayDuration::ALL[i]));
            }
        }
        for (i, cell) in self.buffer_cells.iter().enumerate() {
            if cell.contains(x, y) {
                return Some(PanelControl::Buffer(BUFFER_MODES[i]));
            }
        }
        None
    }
}

/// Compute the panel geometry for DPI `scale` (1.0 at 96 DPI).
pub fn panel_layout(scale: f32) -> PanelLayout {
    let s = if scale > 0.0 { scale } else { 1.0 };
    let r = |x: f32, y: f32, w: f32, h: f32| FRect {
        x: x * s,
        y: y * s,
        w: w * s,
        h: h * s,
    };
    let p = |x: f32, y: f32| (x * s, y * s);
    let switch_at = |row: FRect| FRect {
        x: (LOGICAL_WIDTH - LOGICAL_PAD - SWITCH_W) * s,
        y: row.y + (row.h - SWITCH_H * s) * 0.5,
        w: SWITCH_W * s,
        h: SWITCH_H * s,
    };
    let replay_row = r(ROW_X, REPLAY_ROW_Y, ROW_W, ROW_H);
    let desktop_row = r(ROW_X, DESKTOP_ROW_Y, ROW_W, ROW_H_SMALL);
    let game_row = r(ROW_X, GAME_ROW_Y, ROW_W, ROW_H_SMALL);
    let mic_row = r(ROW_X, MIC_ROW_Y, ROW_W, ROW_H);
    let dur_cell_w = (SEG_W - 5.0 * SEG_GAP) / 6.0;
    let duration_cells = std::array::from_fn(|i| {
        r(
            SEG_X + i as f32 * (dur_cell_w + SEG_GAP),
            DURATION_SEG_Y,
            dur_cell_w,
            SEG_H,
        )
    });
    let buf_cell_w = (SEG_W - 2.0 * SEG_GAP) / 3.0;
    let buffer_cells = std::array::from_fn(|i| {
        r(
            SEG_X + i as f32 * (buf_cell_w + SEG_GAP),
            BUFFER_SEG_Y,
            buf_cell_w,
            SEG_H,
        )
    });
    PanelLayout {
        scale: s,
        width: LOGICAL_WIDTH * s,
        height: LOGICAL_HEIGHT * s,
        title_pos: p(LOGICAL_PAD, HEADER_Y + 2.0),
        close: r(
            LOGICAL_WIDTH - LOGICAL_PAD - CLOSE_SIZE,
            HEADER_Y - 1.0,
            CLOSE_SIZE,
            CLOSE_SIZE,
        ),
        divider_header: r(LOGICAL_PAD, DIVIDER1_Y, SEG_W, 1.0),
        replay_row,
        replay_switch: switch_at(replay_row),
        capture_label: p(LOGICAL_PAD, CAPTURE_LABEL_Y),
        desktop_row,
        desktop_switch: switch_at(desktop_row),
        game_row,
        game_switch: switch_at(game_row),
        mic_row,
        mic_switch: switch_at(mic_row),
        duration_label: p(LOGICAL_PAD, DURATION_LABEL_Y),
        duration_seg: r(SEG_X, DURATION_SEG_Y, SEG_W, SEG_H),
        duration_cells,
        buffer_label: p(LOGICAL_PAD, BUFFER_LABEL_Y),
        buffer_seg: r(SEG_X, BUFFER_SEG_Y, SEG_W, SEG_H),
        buffer_cells,
        footer_divider: r(LOGICAL_PAD, FOOTER_DIV_Y, SEG_W, 1.0),
        footer_center: p(LOGICAL_WIDTH * 0.5, FOOTER_Y),
        switch_size: p(SWITCH_W, SWITCH_H),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click(l: &PanelLayout, r: FRect) -> Option<PanelControl> {
        let (cx, cy) = r.center();
        l.control_at(cx, cy)
    }

    #[test]
    fn durations_and_buffer_labels() {
        assert_eq!(ReplayDuration::ALL.len(), 6);
        let labels: Vec<&str> = ReplayDuration::ALL.iter().map(|d| d.label()).collect();
        assert_eq!(labels, ["10s", "30s", "60s", "2m", "5m", "10m"]);
        let secs: Vec<u32> = ReplayDuration::ALL.iter().map(|d| d.seconds()).collect();
        assert_eq!(secs, [10, 30, 60, 120, 300, 600]);
        for d in ReplayDuration::ALL {
            assert_eq!(ReplayDuration::from_seconds(d.seconds()), d);
        }
        assert_eq!(ReplayDuration::from_seconds(45), ReplayDuration::Sec30);
        assert_eq!(ReplayDuration::from_seconds(1), ReplayDuration::Sec10);
        assert_eq!(ReplayDuration::from_seconds(9999), ReplayDuration::Min10);
        assert_eq!(buffer_label(BufferMode::Ram), "RAM");
        assert_eq!(buffer_label(BufferMode::Disk), "Disk");
        assert_eq!(buffer_label(BufferMode::Hybrid), "Hybrid");
        assert_eq!(FOOTER_NOTE, "Works in Borderless Windowed.");
        assert_eq!(PANEL_TITLE, "Leapa");
    }

    #[test]
    fn layout_hit_tests_every_control_at_1x() {
        let l = panel_layout(1.0);
        assert_eq!((l.width, l.height), (LOGICAL_WIDTH, LOGICAL_HEIGHT));
        assert_eq!(click(&l, l.close), Some(PanelControl::Close));
        assert_eq!(click(&l, l.replay_row), Some(PanelControl::ReplayToggle));
        assert_eq!(click(&l, l.replay_switch), Some(PanelControl::ReplayToggle));
        assert_eq!(click(&l, l.desktop_row), Some(PanelControl::DesktopToggle));
        assert_eq!(click(&l, l.game_row), Some(PanelControl::GameToggle));
        assert_eq!(click(&l, l.mic_row), Some(PanelControl::MicToggle));
        for (i, d) in ReplayDuration::ALL.iter().enumerate() {
            assert_eq!(
                click(&l, l.duration_cells[i]),
                Some(PanelControl::Duration(*d))
            );
        }
        for (i, m) in BUFFER_MODES.iter().enumerate() {
            assert_eq!(click(&l, l.buffer_cells[i]), Some(PanelControl::Buffer(*m)));
        }
        // Labels, gaps, and empty areas are not clickable.
        assert_eq!(
            l.control_at(l.capture_label.0 + 4.0, l.capture_label.1 + 4.0),
            None
        );
        assert_eq!(
            l.control_at(l.duration_label.0 + 4.0, l.duration_label.1 + 4.0),
            None
        );
        assert_eq!(
            l.control_at(l.buffer_label.0 + 4.0, l.buffer_label.1 + 4.0),
            None
        );
        // Gap between two duration cells.
        let gap_x = (l.duration_cells[0].right() + l.duration_cells[1].x) * 0.5;
        assert_eq!(l.control_at(gap_x, l.duration_seg.y + 5.0), None);
        // Footer note area.
        assert_eq!(
            l.control_at(l.footer_center.0, l.footer_center.1 + 4.0),
            None
        );
        // Outside the panel.
        assert_eq!(l.control_at(-1.0, 5.0), None);
        assert_eq!(l.control_at(5.0, l.height + 1.0), None);
        // Header title area is not clickable, close button is.
        assert_eq!(l.control_at(l.title_pos.0 + 4.0, l.title_pos.1 + 4.0), None);
    }

    #[test]
    fn layout_scales_with_dpi() {
        let l1 = panel_layout(1.0);
        let l2 = panel_layout(1.5);
        assert!((l2.width - l1.width * 1.5).abs() < 0.01);
        assert!((l2.height - l1.height * 1.5).abs() < 0.01);
        let (cx, cy) = l2.replay_row.center();
        assert_eq!(l2.control_at(cx, cy), Some(PanelControl::ReplayToggle));
        let (cx, cy) = l2.close.center();
        assert_eq!(l2.control_at(cx, cy), Some(PanelControl::Close));
        // A point that hits a control at 1x but is outside the panel at 0.5x.
        let l_half = panel_layout(0.5);
        assert_eq!(l_half.control_at(l2.width + 10.0, 10.0), None);
    }

    #[test]
    fn toggles_flip_and_emit_typed_commands() {
        let s = PanelState::default();
        assert!(s.replay_enabled && s.desktop_capture && s.game_capture && !s.mic_muted);

        let (s1, c) = apply_control(&s, PanelControl::ReplayToggle);
        assert!(!s1.replay_enabled);
        assert_eq!(c, Some(PanelCommand::SetReplayEnabled(false)));

        let (s2, c) = apply_control(&s, PanelControl::DesktopToggle);
        assert!(!s2.desktop_capture);
        assert_eq!(c, Some(PanelCommand::SetDesktopCapture(false)));

        let (s3, c) = apply_control(&s, PanelControl::GameToggle);
        assert!(!s3.game_capture);
        assert_eq!(c, Some(PanelCommand::SetGameCapture(false)));

        let (s4, c) = apply_control(&s, PanelControl::MicToggle);
        assert!(s4.mic_muted);
        assert_eq!(c, Some(PanelCommand::SetMicMuted(true)));
        // Toggling again unmutes.
        let (s5, c) = apply_control(&s4, PanelControl::MicToggle);
        assert!(!s5.mic_muted);
        assert_eq!(c, Some(PanelCommand::SetMicMuted(false)));

        let (_, c) = apply_control(&s, PanelControl::Close);
        assert_eq!(c, Some(PanelCommand::CloseRequested));
    }

    #[test]
    fn selectors_emit_only_on_change() {
        let s = PanelState::default();
        // Re-selecting the current value is a no-op.
        let (s_same, c) = apply_control(&s, PanelControl::Duration(ReplayDuration::Sec30));
        assert_eq!(s_same, s);
        assert_eq!(c, None);
        let (s2, c) = apply_control(&s, PanelControl::Duration(ReplayDuration::Min5));
        assert_eq!(s2.replay_duration, ReplayDuration::Min5);
        assert_eq!(
            c,
            Some(PanelCommand::SetReplayDuration(ReplayDuration::Min5))
        );

        let (s_b, c) = apply_control(&s, PanelControl::Buffer(BufferMode::Ram));
        assert_eq!(s_b, s);
        assert_eq!(c, None);
        let (s3, c) = apply_control(&s, PanelControl::Buffer(BufferMode::Hybrid));
        assert_eq!(s3.buffer_mode, BufferMode::Hybrid);
        assert_eq!(c, Some(PanelCommand::SetBufferMode(BufferMode::Hybrid)));
    }
}
