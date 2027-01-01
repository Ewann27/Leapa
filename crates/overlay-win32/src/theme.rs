//! Brand constants extracted from `assets/brand/System.dc.html` and
//! `assets/brand/Product.dc.html` (Obsidian Violet palette, Leapa mark, voice).
//!
//! Voice rules: short, calm, factual — say "Clip saved", not "Epic moment
//! captured!". The toast copy lives in [`crate::layout::ToastKind::title`] /
//! `detail`.

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

// --- Obsidian Violet palette (sRGB) ----------------------------------------
pub const BG: (u8, u8, u8) = (0x09, 0x09, 0x0B); // #09090B background
pub const SURFACE: (u8, u8, u8) = (0x11, 0x11, 0x14); // #111114 surface
pub const PANEL: (u8, u8, u8) = (0x18, 0x18, 0x1D); // #18181D panel / toast pill
pub const TEXT: (u8, u8, u8) = (0xF4, 0xF4, 0xF5); // #F4F4F5 text
pub const MUTED: (u8, u8, u8) = (0xA1, 0xA1, 0xAA); // #A1A1AA muted
pub const VIOLET: (u8, u8, u8) = (0x8B, 0x5C, 0xF6); // #8B5CF6 accent
pub const VIOLET_HOVER: (u8, u8, u8) = (0x7C, 0x3A, 0xED); // #7C3AED
pub const SUCCESS: (u8, u8, u8) = (0x10, 0xB9, 0x81); // #10B981
pub const WARNING: (u8, u8, u8) = (0xF5, 0x9E, 0x0B); // #F59E0B
pub const DANGER: (u8, u8, u8) = (0xEF, 0x44, 0x44); // #EF4444
/// Hairline borders / inactive switch track (#27272A, from System.dc.html).
pub const BORDER: (u8, u8, u8) = (0x27, 0x27, 0x2A);
/// Pressed row tint (slightly lifted panel colour).
pub const PRESSED: (u8, u8, u8) = (0x1E, 0x1E, 0x24);

/// Interface font (DirectWrite family name) used for body / controls.
/// Falls back to [`FONT_FALLBACK`] when Inter is not installed on the machine.
pub const FONT_UI: &str = "Inter";
/// Display font for the "Leapa" name / headlines (brand: Sora 600).
pub const FONT_DISPLAY: &str = "Sora";
pub const FONT_FALLBACK: &str = "Segoe UI";

/// Straight-alpha `D2D1_COLOR_F` (D2D premultiplies into the PBGRA target).
pub fn rgba(c: (u8, u8, u8), a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.0 as f32 / 255.0,
        g: c.1 as f32 / 255.0,
        b: c.2 as f32 / 255.0,
        a: a.clamp(0.0, 1.0),
    }
}

// --- Leapa mark, viewBox "0 0 64 64" (from the brand SVG) -------------------

pub const LOGO_VIEWBOX: f32 = 64.0;

/// Arc stroke: `M50 42C50 8 14 8 14 40` -> [start, ctrl1, ctrl2, end].
pub const LOGO_ARC: [(f32, f32); 4] = [(50.0, 42.0), (50.0, 8.0), (14.0, 8.0), (14.0, 40.0)];
/// Arrow head: `M5 33L14 42L23 33`.
pub const LOGO_ARROW: [(f32, f32); 3] = [(5.0, 33.0), (14.0, 42.0), (23.0, 33.0)];
/// Dot: `cx="50" cy="53" r="5.5"`.
pub const LOGO_DOT: (f32, f32, f32) = (50.0, 53.0, 5.5);

/// Stroke width of the glyph inside its 64×64 viewBox (brand: 9 for the small
/// app-icon/toast mark, 7 for large sizes).
pub const LOGO_STROKE_TILE: f32 = 9.0;
