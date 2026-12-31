//! Pure layout / placement / animation model for the overlay HUD (no Win32
//! calls here, everything unit-tested).

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::theme;

/// What a toast says. Copy follows the brand voice: short, calm, factual.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToastKind {
    /// Hero pill: Leapa mark + "Clip saved · 00:30" (tabular duration).
    ClipSaved { duration: String },
    /// Compact: "Bookmark added".
    BookmarkAdded,
    /// Compact: "Mic muted".
    MicMuted,
    /// Compact: "Mic on".
    MicOn,
    /// Compact status: "Encoder warning · <detail>".
    EncoderWarning(String),
    /// Compact status: "Encoder recovered · <detail>".
    EncoderRecovered(String),
}

impl ToastKind {
    /// `ToastKind::ClipSaved` with a `MM:SS` label built from `seconds`.
    pub fn clip_saved(seconds: u32) -> Self {
        ToastKind::ClipSaved {
            duration: format_duration_label(seconds),
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            ToastKind::ClipSaved { .. } => "Clip saved",
            ToastKind::BookmarkAdded => "Bookmark added",
            ToastKind::MicMuted => "Mic muted",
            ToastKind::MicOn => "Mic on",
            ToastKind::EncoderWarning(_) => "Encoder warning",
            ToastKind::EncoderRecovered(_) => "Encoder recovered",
        }
    }

    pub fn detail(&self) -> Option<&str> {
        match self {
            ToastKind::ClipSaved { duration } => Some(duration.as_str()),
            ToastKind::EncoderWarning(d) | ToastKind::EncoderRecovered(d) => Some(d.as_str()),
            ToastKind::BookmarkAdded | ToastKind::MicMuted | ToastKind::MicOn => None,
        }
    }

    /// One-line text drawn in the pill, e.g. `Clip saved · 00:30`.
    pub fn line(&self) -> String {
        match self.detail() {
            Some(d) if !d.is_empty() => format!("{} · {}", self.title(), d),
            _ => self.title().to_string(),
        }
    }

    /// True for the hero "Clip saved" pill (32 px tile, 15 px text); other kinds
    /// are compact pills (24 px tile, 13 px text).
    pub fn is_hero(&self) -> bool {
        matches!(self, ToastKind::ClipSaved { .. })
    }

    /// Auto-hide delay used when the caller passes `0` / wants the default.
    pub fn default_duration_ms(&self) -> u32 {
        match self {
            ToastKind::ClipSaved { .. } => 2600,
            ToastKind::BookmarkAdded => 1800,
            ToastKind::MicMuted | ToastKind::MicOn => 1500,
            ToastKind::EncoderWarning(_) | ToastKind::EncoderRecovered(_) => 3200,
        }
    }

    /// Tile background accent (the Leapa mark's tile) for this kind.
    pub fn accent(&self) -> (u8, u8, u8) {
        match self {
            ToastKind::ClipSaved { .. } | ToastKind::BookmarkAdded => theme::VIOLET,
            ToastKind::MicMuted => theme::WARNING,
            ToastKind::MicOn => theme::SUCCESS,
            ToastKind::EncoderWarning(_) => theme::WARNING,
            ToastKind::EncoderRecovered(_) => theme::SUCCESS,
        }
    }
}

/// `MM:SS` label for a clip duration in seconds (minutes are not wrapped at 60).
pub fn format_duration_label(seconds: u32) -> String {
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

/// A monitor rectangle in virtual-screen physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub primary: bool,
}

impl MonitorRect {
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
}

/// Where the toast is pinned. Corner / edge anchors follow a monitor; `Free`
/// uses the stored `(x, y)` physical pixel position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ToastAnchor {
    TopLeft,
    #[default]
    TopRight,
    BottomLeft,
    BottomRight,
    TopCenter,
    BottomCenter,
    LeftCenter,
    RightCenter,
    Free,
}

impl ToastAnchor {
    pub fn label(self) -> &'static str {
        match self {
            ToastAnchor::TopLeft => "Top left",
            ToastAnchor::TopRight => "Top right",
            ToastAnchor::BottomLeft => "Bottom left",
            ToastAnchor::BottomRight => "Bottom right",
            ToastAnchor::TopCenter => "Top center",
            ToastAnchor::BottomCenter => "Bottom center",
            ToastAnchor::LeftCenter => "Left center",
            ToastAnchor::RightCenter => "Right center",
            ToastAnchor::Free => "Free",
        }
    }

    /// The 8 snap anchors (everything except `Free`).
    pub const SNAPS: [ToastAnchor; 8] = [
        ToastAnchor::TopLeft,
        ToastAnchor::TopRight,
        ToastAnchor::BottomLeft,
        ToastAnchor::BottomRight,
        ToastAnchor::TopCenter,
        ToastAnchor::BottomCenter,
        ToastAnchor::LeftCenter,
        ToastAnchor::RightCenter,
    ];
}

/// Persisted toast position. `anchor != Free` means "pinned to that monitor's
/// corner/edge" (x/y still hold the last resolved position for reference);
/// `anchor == Free` uses `(x, y)` directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToastPlacement {
    pub anchor: ToastAnchor,
    pub x: i32,
    pub y: i32,
    pub monitor: usize,
}

impl Default for ToastPlacement {
    fn default() -> Self {
        Self {
            anchor: ToastAnchor::TopRight,
            x: 0,
            y: 0,
            monitor: 0,
        }
    }
}

impl ToastPlacement {
    /// Default clip-saved position: upper-right corner of the captured monitor.
    pub fn top_right(monitor: usize) -> Self {
        Self {
            anchor: ToastAnchor::TopRight,
            x: 0,
            y: 0,
            monitor,
        }
    }

    /// Load a placement from a JSON config file; `None` if missing/unreadable.
    pub fn load(path: &Path) -> Option<ToastPlacement> {
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Persist as pretty JSON (creates parent directories).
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
}

/// Bounding box (x, y, w, h) of all monitors; `(0, 0, 0, 0)` when empty.
pub fn virtual_rect(monitors: &[MonitorRect]) -> (i32, i32, i32, i32) {
    let Some(first) = monitors.first() else {
        return (0, 0, 0, 0);
    };
    let mut x0 = first.x;
    let mut y0 = first.y;
    let mut x1 = first.right();
    let mut y1 = first.bottom();
    for m in &monitors[1..] {
        x0 = x0.min(m.x);
        y0 = y0.min(m.y);
        x1 = x1.max(m.right());
        y1 = y1.max(m.bottom());
    }
    (x0, y0, x1 - x0, y1 - y0)
}

/// Top-left position of a toast of size `(w, h)` pinned to `anchor` on
/// `monitor`, inset by `margin` physical pixels.
pub fn anchor_position(
    anchor: ToastAnchor,
    monitor: &MonitorRect,
    w: i32,
    h: i32,
    margin: i32,
) -> (i32, i32) {
    let left = monitor.x + margin;
    let right = monitor.right() - margin - w;
    let top = monitor.y + margin;
    let bottom = monitor.bottom() - margin - h;
    let cx = monitor.x + (monitor.w - w) / 2;
    let cy = monitor.y + (monitor.h - h) / 2;
    match anchor {
        ToastAnchor::TopLeft => (left, top),
        ToastAnchor::TopRight => (right, top),
        ToastAnchor::BottomLeft => (left, bottom),
        ToastAnchor::BottomRight => (right, bottom),
        ToastAnchor::TopCenter => (cx, top),
        ToastAnchor::BottomCenter => (cx, bottom),
        ToastAnchor::LeftCenter => (left, cy),
        ToastAnchor::RightCenter => (right, cy),
        ToastAnchor::Free => (left, top),
    }
}

/// Index of the monitor containing `(x, y)`; falls back to the nearest monitor
/// by center distance, then `0`.
pub fn monitor_index_at(monitors: &[MonitorRect], x: i32, y: i32) -> usize {
    if let Some(i) = monitors.iter().position(|m| m.contains(x, y)) {
        return i;
    }
    monitors
        .iter()
        .enumerate()
        .min_by_key(|(_, m)| {
            let dx = (m.x + m.w / 2 - x) as i64;
            let dy = (m.y + m.h / 2 - y) as i64;
            dx * dx + dy * dy
        })
        .map(|(i, _)| i)
        .unwrap_or(0)
}

/// Resolve the toast's top-left physical pixel position from a placement.
pub fn resolve_position(
    placement: &ToastPlacement,
    size: (i32, i32),
    monitors: &[MonitorRect],
    margin: i32,
) -> (i32, i32) {
    let (w, h) = size;
    if placement.anchor != ToastAnchor::Free
        && let Some(m) = monitors.get(placement.monitor).or_else(|| monitors.first())
    {
        return anchor_position(placement.anchor, m, w, h, margin);
    }
    // Free: clamp the whole toast inside the virtual screen.
    let (vx, vy, vw, vh) = virtual_rect(monitors);
    if vw <= 0 || vh <= 0 {
        return (placement.x, placement.y);
    }
    let max_x = (vx + vw - w).max(vx);
    let max_y = (vy + vh - h).max(vy);
    (placement.x.clamp(vx, max_x), placement.y.clamp(vy, max_y))
}

/// Result of snapping a dragged toast position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapResult {
    pub x: i32,
    pub y: i32,
    pub anchor: ToastAnchor,
    pub monitor: usize,
}

impl SnapResult {
    pub fn placement(&self) -> ToastPlacement {
        ToastPlacement {
            anchor: self.anchor,
            x: self.x,
            y: self.y,
            monitor: self.monitor,
        }
    }
}

/// Smart corner/edge snapping: if the dragged toast's top-left `(raw_x, raw_y)`
/// is within `snap_px` of any of the 8 anchor positions of any monitor, snap to
/// that anchor; otherwise clamp the whole toast into the virtual screen and
/// report `Free` (with the monitor under the toast center).
pub fn snap_position(
    raw_x: i32,
    raw_y: i32,
    w: i32,
    h: i32,
    monitors: &[MonitorRect],
    margin: i32,
    snap_px: i32,
) -> SnapResult {
    let (vx, vy, vw, vh) = virtual_rect(monitors);
    let raw_x = if vw > 0 {
        raw_x.clamp(vx, (vx + vw - w).max(vx))
    } else {
        raw_x
    };
    let raw_y = if vh > 0 {
        raw_y.clamp(vy, (vy + vh - h).max(vy))
    } else {
        raw_y
    };

    let mut best: Option<(i64, SnapResult)> = None;
    for (mi, m) in monitors.iter().enumerate() {
        for anchor in ToastAnchor::SNAPS {
            let (ax, ay) = anchor_position(anchor, m, w, h, margin);
            let dx = (raw_x - ax) as i64;
            let dy = (raw_y - ay) as i64;
            // Euclidean distance to the anchor; must be within the snap radius.
            let d2 = dx * dx + dy * dy;
            if d2 <= (snap_px as i64) * (snap_px as i64)
                && best.as_ref().is_none_or(|(bd, _)| d2 < *bd)
            {
                best = Some((
                    d2,
                    SnapResult {
                        x: ax,
                        y: ay,
                        anchor,
                        monitor: mi,
                    },
                ));
            }
        }
    }
    if let Some((_, s)) = best {
        return s;
    }
    let center_x = raw_x + w / 2;
    let center_y = raw_y + h / 2;
    SnapResult {
        x: raw_x,
        y: raw_y,
        anchor: ToastAnchor::Free,
        monitor: monitor_index_at(monitors, center_x, center_y),
    }
}

// --- animation -------------------------------------------------------------

/// Subtle confirmation pulse duration (ms) at toast start.
pub const TOAST_PULSE_MS: u32 = 320;
/// Fade-out duration (ms) at the end of a toast's life.
pub const TOAST_FADE_MS: u32 = 380;
/// Short fade-in (ms) at toast start.
pub const TOAST_FADE_IN_MS: u32 = 110;

/// Animation state computed purely from elapsed time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToastAnim {
    /// Global opacity 0..=1 (fade in / hold / fade out).
    pub alpha: f32,
    /// Confirmation pulse progress: 0..=1 during the first `TOAST_PULSE_MS`,
    /// then 1.0 (pulse finished).
    pub pulse: f32,
}

/// Linear alpha envelope with a short fade-in and a fade-out over the last
/// `TOAST_FADE_MS` of `duration_ms`, plus the one-shot confirmation pulse.
pub fn toast_animation(elapsed_ms: u32, duration_ms: u32) -> ToastAnim {
    let d = duration_ms.max(1);
    let e = elapsed_ms.min(d) as f32;
    let fade_in = (e / TOAST_FADE_IN_MS.max(1) as f32).clamp(0.0, 1.0);
    let fade_out_start = d.saturating_sub(TOAST_FADE_MS) as f32;
    let fade_out = if e <= fade_out_start {
        1.0
    } else {
        ((d as f32 - e) / TOAST_FADE_MS.max(1) as f32).clamp(0.0, 1.0)
    };
    ToastAnim {
        alpha: (fade_in * fade_out).clamp(0.0, 1.0),
        pulse: (e / TOAST_PULSE_MS.max(1) as f32).clamp(0.0, 1.0),
    }
}

/// Cubic ease-out for the pulse.
pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitors() -> Vec<MonitorRect> {
        vec![
            MonitorRect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
                primary: true,
            },
            MonitorRect {
                x: 1920,
                y: 0,
                w: 1280,
                h: 1024,
                primary: false,
            },
        ]
    }

    #[test]
    fn brand_voice_lines() {
        assert_eq!(ToastKind::clip_saved(30).line(), "Clip saved · 00:30");
        assert_eq!(ToastKind::clip_saved(90).line(), "Clip saved · 01:30");
        assert_eq!(ToastKind::BookmarkAdded.line(), "Bookmark added");
        assert_eq!(ToastKind::MicMuted.line(), "Mic muted");
        assert_eq!(ToastKind::MicOn.line(), "Mic on");
        assert_eq!(
            ToastKind::EncoderWarning("H.264 unavailable, using software".into()).line(),
            "Encoder warning · H.264 unavailable, using software"
        );
        assert_eq!(ToastKind::clip_saved(5).title(), "Clip saved");
        assert!(
            !ToastKind::clip_saved(5)
                .line()
                .to_lowercase()
                .contains("epic")
        );
        assert_eq!(format_duration_label(0), "00:00");
        assert_eq!(format_duration_label(61), "01:01");
        assert_eq!(format_duration_label(3599), "59:59");
    }

    #[test]
    fn anchor_positions_use_margin() {
        let m = monitors()[0];
        assert_eq!(
            anchor_position(ToastAnchor::TopRight, &m, 220, 48, 24),
            (1920 - 24 - 220, 24)
        );
        assert_eq!(
            anchor_position(ToastAnchor::TopLeft, &m, 220, 48, 24),
            (24, 24)
        );
        assert_eq!(
            anchor_position(ToastAnchor::BottomRight, &m, 220, 48, 24),
            (1920 - 24 - 220, 1080 - 24 - 48)
        );
        assert_eq!(
            anchor_position(ToastAnchor::BottomLeft, &m, 220, 48, 24),
            (24, 1080 - 24 - 48)
        );
        assert_eq!(
            anchor_position(ToastAnchor::TopCenter, &m, 220, 48, 24),
            ((1920 - 220) / 2, 24)
        );
        assert_eq!(
            anchor_position(ToastAnchor::RightCenter, &m, 220, 48, 24),
            (1920 - 24 - 220, (1080 - 48) / 2)
        );
    }

    #[test]
    fn resolve_uses_anchor_then_monitor_index_then_free_clamp() {
        let mons = monitors();
        let p = ToastPlacement::top_right(0);
        assert_eq!(resolve_position(&p, (200, 48), &mons, 24), (1696, 24));
        let p2 = ToastPlacement {
            anchor: ToastAnchor::TopLeft,
            x: 0,
            y: 0,
            monitor: 1,
        };
        assert_eq!(resolve_position(&p2, (200, 48), &mons, 24), (1920 + 24, 24));
        // out-of-range monitor index falls back to the first monitor
        let p3 = ToastPlacement {
            anchor: ToastAnchor::TopRight,
            x: 0,
            y: 0,
            monitor: 9,
        };
        assert_eq!(resolve_position(&p3, (200, 48), &mons, 24), (1696, 24));
        // Free: clamped to virtual screen (0,0,3200,1080)
        let free = ToastPlacement {
            anchor: ToastAnchor::Free,
            x: 5000,
            y: -50,
            monitor: 0,
        };
        assert_eq!(
            resolve_position(&free, (200, 48), &mons, 24),
            (3200 - 200, 0)
        );
        let free2 = ToastPlacement {
            anchor: ToastAnchor::Free,
            x: 500,
            y: 300,
            monitor: 0,
        };
        assert_eq!(resolve_position(&free2, (200, 48), &mons, 24), (500, 300));
    }

    #[test]
    fn virtual_rect_spans_all_monitors() {
        assert_eq!(virtual_rect(&monitors()), (0, 0, 3200, 1080));
        let offset = vec![
            MonitorRect {
                x: -1920,
                y: 0,
                w: 1920,
                h: 1080,
                primary: false,
            },
            MonitorRect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
                primary: true,
            },
        ];
        assert_eq!(virtual_rect(&offset), (-1920, 0, 3840, 1080));
    }

    #[test]
    fn snap_pulls_to_corner_and_edge_anchors() {
        let mons = monitors();
        let (w, h) = (220, 48);
        // Near the top-right corner of monitor 0 (anchor pos 1676, 24) within 28 px -> snaps.
        let s = snap_position(1680, 30, w, h, &mons, 24, 28);
        assert_eq!(s.anchor, ToastAnchor::TopRight);
        assert_eq!((s.x, s.y), (1676, 24));
        assert_eq!(s.monitor, 0);
        // Near the bottom-center of monitor 0 -> snaps to BottomCenter.
        let (bx, by) = anchor_position(ToastAnchor::BottomCenter, &mons[0], w, h, 24);
        let s = snap_position(bx + 10, by - 10, w, h, &mons, 24, 28);
        assert_eq!(s.anchor, ToastAnchor::BottomCenter);
        assert_eq!((s.x, s.y), (bx, by));
        // Near the top-left of monitor 1 -> snaps to that monitor's TopLeft.
        let s = snap_position(1920 + 30, 30, w, h, &mons, 24, 28);
        assert_eq!(s.anchor, ToastAnchor::TopLeft);
        assert_eq!(s.monitor, 1);
        assert_eq!((s.x, s.y), (1944, 24));
        // Mid-screen, far from every anchor -> Free, keeps the raw position.
        let s = snap_position(700, 420, w, h, &mons, 24, 28);
        assert_eq!(s.anchor, ToastAnchor::Free);
        assert_eq!((s.x, s.y), (700, 420));
        assert_eq!(s.monitor, 0);
        // Free but dragged off-screen -> clamped inside the virtual screen.
        let s = snap_position(3500, 2000, w, h, &mons, 24, 28);
        assert_eq!(s.anchor, ToastAnchor::Free);
        assert_eq!((s.x, s.y), (3200 - 220, 1080 - 48));
        assert_eq!(s.monitor, 1);
    }

    #[test]
    fn placement_json_roundtrip_with_defaults() {
        let p = ToastPlacement {
            anchor: ToastAnchor::BottomLeft,
            x: 24,
            y: 1008,
            monitor: 1,
        };
        let json = serde_json::to_string(&p).unwrap();
        assert!(json.contains("\"anchor\":\"bottom-left\""), "{json}");
        let back: ToastPlacement = serde_json::from_str(&json).unwrap();
        assert_eq!(back, p);
        // Missing fields fall back to defaults (TopRight / monitor 0).
        let d: ToastPlacement = serde_json::from_str("{}").unwrap();
        assert_eq!(d.anchor, ToastAnchor::TopRight);
        assert_eq!(d.monitor, 0);
        let free: ToastPlacement =
            serde_json::from_str(r#"{"anchor":"free","x":500,"y":300,"monitor":0}"#).unwrap();
        assert_eq!(free.anchor, ToastAnchor::Free);
        assert_eq!((free.x, free.y), (500, 300));
    }

    #[test]
    fn placement_save_load_file() {
        let dir = std::env::temp_dir().join("leapa_overlay_test");
        let path = dir.join("toast.json");
        let p = ToastPlacement {
            anchor: ToastAnchor::Free,
            x: 42,
            y: 43,
            monitor: 0,
        };
        p.save(&path).unwrap();
        assert_eq!(ToastPlacement::load(&path), Some(p));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn toast_animation_envelope_and_pulse() {
        let a0 = toast_animation(0, 2000);
        assert!(a0.alpha < 0.01 && a0.pulse == 0.0);
        let a1 = toast_animation(TOAST_FADE_IN_MS, 2000);
        assert!((a1.alpha - 1.0).abs() < 1e-6);
        let mid = toast_animation(1000, 2000);
        assert!((mid.alpha - 1.0).abs() < 1e-6);
        assert_eq!(mid.pulse, 1.0);
        let p = toast_animation(TOAST_PULSE_MS / 2, 2000);
        assert!((p.pulse - 0.5).abs() < 0.02);
        let late = toast_animation(1900, 2000);
        assert!(
            late.alpha > 0.1 && late.alpha < 0.9,
            "fading: {}",
            late.alpha
        );
        let end = toast_animation(2000, 2000);
        assert_eq!(end.alpha, 0.0);
        // never negative or > 1
        for e in 0..=2200 {
            let a = toast_animation(e, 2000);
            assert!((0.0..=1.0).contains(&a.alpha));
            assert!((0.0..=1.0).contains(&a.pulse));
        }
    }

    #[test]
    fn ease_out_cubic_bounds() {
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert!(ease_out_cubic(0.5) > 0.5);
    }
}
