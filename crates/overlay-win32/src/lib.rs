//! # overlay-win32
//! In-game feedback that costs **zero WebView2**: a raw Win32 layered, topmost,
//! transparent, non-activating, tool window painted with Direct2D. Used for the
//! "clip saved" toast and the interactive hover/drag screen-region picker.
//!
//! Anti-cheat note: when Anti-Cheat Safe Mode is active we do NOT set
//! `WDA_EXCLUDEFROMCAPTURE` on the overlay. See `docs/ANTI_CHEAT_POLICY.md`.

#[derive(Debug, thiserror::Error)]
pub enum OverlayError {
    #[error("window creation failed: {0}")]
    Win32(String),
    #[error("not implemented yet: {0}")]
    NotImplemented(&'static str),
}

/// Extends for the layered topmost overlay window style mask.
pub const OVERLAY_EX_STYLES: u32 =
    WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;

pub const WS_EX_TOPMOST: u32 = 0x0000_0008;
pub const WS_EX_LAYERED: u32 = 0x0008_0000;
pub const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
pub const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
pub const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;

/// A toast the daemon can raise after saving a clip.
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
    fn styles_do_not_include_noredirectbitmap() {
        // Guard the anti-cheat invariant: no capture-excluding style on the overlay.
        const WS_EX_NOREDIRECTBITMAP: u32 = 0x2000_0000;
        assert_eq!(OVERLAY_EX_STYLES & WS_EX_NOREDIRECTBITMAP, 0);
    }
}
