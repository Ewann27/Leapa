//! # overlay-win32
//! In-game feedback that costs **zero WebView2**: raw Win32 layered, topmost,
//! transparent, non-activating tool windows painted with Direct2D/DirectWrite
//! (pre-multiplied alpha, grayscale AA, pushed via `UpdateLayeredWindow`).
//!
//! Two surfaces:
//! - [`ToastWindow`] — the "Clip saved · 00:30" pill (upper-right of the
//!   captured monitor by default) plus compact status pills (bookmark, mic,
//!   encoder warning/recovery). Always click-through
//!   (`WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`).
//! - [`PositionPicker`] — full-virtual-screen scrim where the toast preview is
//!   dragged anywhere across monitors with corner/edge snapping and a
//!   coordinate readout. It removes `WS_EX_TRANSPARENT` only while active and
//!   restores `WS_EX_TRANSPARENT | WS_EX_NOACTIVATE` immediately on
//!   confirm/cancel. The chosen position is a [`layout::ToastPlacement`] that
//!   round-trips through JSON.
//! - [`QuickPanel`] — compact hotkey-toggleable quick-settings panel (Replay,
//!   Desktop/Game capture, Mic mute, Replay length, Buffer mode) that emits
//!   typed [`PanelCommand`]s and only repaints on hover/click/state change.
//!
//! Anti-cheat note: when Anti-Cheat Safe Mode is active we do NOT call
//! `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` on the overlay (that flag
//! is itself a detection signal). See `docs/ANTI_CHEAT_POLICY.md`. The layered
//! surfaces use `WS_EX_NOREDIRECTBITMAP` + `WS_EX_NOACTIVATE` + `WS_EX_TOOLWINDOW`
//! and never take focus from the game.

mod gfx;
mod icon;
pub mod layout;
mod panel;
pub mod panel_model;
mod picker;
mod theme;
mod toast;
mod win;

use std::path::Path;

pub use icon::{BrandIconImage, render_brand_icon_rgba};
pub use layout::{
    MonitorRect, SnapResult, ToastAnchor, ToastAnim, ToastKind, ToastPlacement, anchor_position,
    format_duration_label, monitor_index_at, resolve_position, snap_position, toast_animation,
    virtual_rect,
};
pub use panel::{QuickPanel, command_buffer_mode, command_seconds};
pub use panel_model::{
    PanelCommand, PanelControl, PanelState, ReplayDuration, apply_control, panel_layout,
};
pub use picker::{PickerOutcome, PositionPicker};
pub use toast::ToastWindow;

#[derive(Debug, thiserror::Error)]
pub enum OverlayError {
    #[error("window creation failed: {0}")]
    Win32(String),
    #[error("not implemented yet: {0}")]
    NotImplemented(&'static str),
}

/// `WS_EX_NOREDIRECTIONBITMAP` (0x00200000; the scaffold had the wrong value
/// 0x20000000, which `CreateWindowExW` rejects with E_INVALIDARG): keeps the
/// layered surface out of DWM redirection.
pub const WS_EX_NOREDIRECTBITMAP: u32 = 0x0020_0000;
pub const WS_EX_TOPMOST: u32 = 0x0000_0008;
pub const WS_EX_LAYERED: u32 = 0x0008_0000;
pub const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
pub const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
pub const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;

/// Toast / HUD window style: topmost layered click-through tool window that
/// never activates and is not redirected by DWM.
pub const OVERLAY_EX_STYLES: u32 = WS_EX_TOPMOST
    | WS_EX_LAYERED
    | WS_EX_TRANSPARENT
    | WS_EX_NOACTIVATE
    | WS_EX_TOOLWINDOW
    | WS_EX_NOREDIRECTBITMAP;

/// Position-picker style **while active**: `WS_EX_TRANSPARENT` is stripped so
/// the overlay receives the pointer; `WS_EX_NOACTIVATE` stays on so the game
/// keeps focus. Restored to [`OVERLAY_EX_STYLES`] on confirm/cancel.
pub const PICKER_ACTIVE_EX_STYLES: u32 =
    WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTBITMAP;

/// Quick-settings panel style **while visible**: interactive (no
/// `WS_EX_TRANSPARENT`) but never activating. Restored to
/// [`OVERLAY_EX_STYLES`] immediately on hide.
pub const PANEL_ACTIVE_EX_STYLES: u32 =
    WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTBITMAP;

/// A toast the daemon can raise after saving a clip (simple title/body form).
#[derive(Debug, Clone, PartialEq)]
pub struct Toast {
    pub title: String,
    pub body: String,
    pub duration_ms: u32,
}

/// A rectangle captured by the interactive region picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Region {
    /// Normalize a drag rectangle so width/height are positive regardless of direction.
    pub fn from_drag(x1: i32, y1: i32, x2: i32, y2: i32) -> Region {
        let x = x1.min(x2);
        let y = y1.min(y2);
        Region {
            x,
            y,
            w: (x2 - x1).unsigned_abs(),
            h: (y2 - y1).unsigned_abs(),
        }
    }
}

/// Brand palette (sRGB) re-exported for the daemon/UI status accents.
pub mod colors {
    pub use crate::theme::{
        BG, DANGER, MUTED, PANEL, SUCCESS, SURFACE, TEXT, VIOLET, VIOLET_HOVER, WARNING,
    };
}

/// Convenience: load a saved placement, falling back to the default upper-right
/// corner when the config file is missing or invalid.
pub fn load_placement_or_default(path: &Path) -> ToastPlacement {
    ToastPlacement::load(path).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_normalizes() {
        let r = Region::from_drag(100, 200, 50, 120);
        assert_eq!(
            r,
            Region {
                x: 50,
                y: 120,
                w: 50,
                h: 80
            }
        );
    }

    #[test]
    fn toast_styles_are_topmost_layered_click_through_and_not_redirected() {
        for bit in [
            WS_EX_TOPMOST,
            WS_EX_LAYERED,
            WS_EX_TRANSPARENT,
            WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW,
            WS_EX_NOREDIRECTBITMAP,
        ] {
            assert_eq!(OVERLAY_EX_STYLES & bit, bit, "missing style bit {bit:#x}");
        }
    }

    #[test]
    fn picker_active_style_is_interactive_but_never_activating() {
        // Pointer must reach the picker while active...
        assert_eq!(PICKER_ACTIVE_EX_STYLES & WS_EX_TRANSPARENT, 0);
        // ...but it must never steal focus from a borderless game, and it keeps
        // topmost/layered/toolwindow/noredirect.
        for bit in [
            WS_EX_TOPMOST,
            WS_EX_LAYERED,
            WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW,
            WS_EX_NOREDIRECTBITMAP,
        ] {
            assert_eq!(PICKER_ACTIVE_EX_STYLES & bit, bit);
        }
        // Restoring OVERLAY_EX_STYLES brings click-through back.
        assert_eq!(OVERLAY_EX_STYLES & WS_EX_TRANSPARENT, WS_EX_TRANSPARENT);
        assert_eq!(PICKER_ACTIVE_EX_STYLES & WS_EX_TRANSPARENT, 0);
    }

    #[test]
    fn panel_active_style_is_interactive_only_while_visible() {
        assert_eq!(PANEL_ACTIVE_EX_STYLES & WS_EX_TRANSPARENT, 0);
        for bit in [
            WS_EX_TOPMOST,
            WS_EX_LAYERED,
            WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW,
            WS_EX_NOREDIRECTBITMAP,
        ] {
            assert_eq!(PANEL_ACTIVE_EX_STYLES & bit, bit);
        }
        // The hidden/restored style regains click-through.
        assert_eq!(OVERLAY_EX_STYLES & WS_EX_TRANSPARENT, WS_EX_TRANSPARENT);
        assert_eq!(OVERLAY_EX_STYLES & WS_EX_NOACTIVATE, WS_EX_NOACTIVATE);
    }
}
