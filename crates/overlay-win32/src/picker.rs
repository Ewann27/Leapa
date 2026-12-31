//! Free screen position picker: a full-virtual-screen scrim where the toast
//! preview is dragged anywhere across monitors, snapping to each monitor's
//! corners / edge midpoints, with a coordinate readout.
//!
//! While active the window strips `WS_EX_TRANSPARENT` (so the pointer reaches
//! it) but keeps `WS_EX_NOACTIVATE` so the foreground game never loses focus.
//! On confirm (left-button release, or Enter) / cancel (Esc, right-click) the
//! window immediately gets `WS_EX_TRANSPARENT | WS_EX_NOACTIVATE` back and is
//! hidden. Input is polled (`GetCursorPos` + `GetAsyncKeyState`), so no window
//! activation or capture is required.

use std::time::Duration;

use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use crate::gfx::OverlayRenderer;
use crate::layout::{
    MonitorRect, ToastAnchor, ToastKind, ToastPlacement, resolve_position, snap_position,
    virtual_rect,
};
use crate::theme;
use crate::toast::pump_thread_messages;
use crate::win::{self, LayeredSurface};
use crate::{OVERLAY_EX_STYLES, OverlayError, PICKER_ACTIVE_EX_STYLES, WS_EX_TRANSPARENT};

const VK_LBUTTON: i32 = 0x01;
const VK_RBUTTON: i32 = 0x02;

/// Result of a position-pick session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickerOutcome {
    /// New placement (on cancel: the original placement, unchanged).
    pub placement: ToastPlacement,
    /// True when the user confirmed (released the drag or pressed Enter).
    pub confirmed: bool,
}

/// The interactive position picker window.
pub struct PositionPicker {
    surface: LayeredSurface,
    renderer: OverlayRenderer,
}

impl PositionPicker {
    /// Create the picker window (hidden; click-through style until [`run`](Self::run)).
    pub fn new() -> Result<Self, OverlayError> {
        let surface = LayeredSurface::new(OVERLAY_EX_STYLES, "Leapa toast position picker")?;
        let renderer = OverlayRenderer::new()?;
        Ok(Self { surface, renderer })
    }

    /// True while the picker is interactive (pointer reaches it: no
    /// `WS_EX_TRANSPARENT`). False when idle / click-through.
    pub fn is_interactive_now(&self) -> bool {
        self.surface.ex_style() & WS_EX_TRANSPARENT == 0
    }

    /// True when the window at `(x, y)` is NOT the picker (click-through works).
    pub fn click_through_at(&self, x: i32, y: i32) -> bool {
        self.surface.click_through_at(x, y)
    }

    /// Run the modal drag session until confirm or cancel.
    ///
    /// - Left mouse button: press to grab the preview (or jump to the pointer),
    ///   drag across monitors; **release** confirms at the snapped position.
    /// - `Enter` confirms the current position; `Esc` / right-click cancels.
    pub fn run(
        &mut self,
        start: &ToastPlacement,
        preview: &ToastKind,
    ) -> Result<PickerOutcome, OverlayError> {
        let monitors = win::monitor_rects();
        let scale = win::dpi_scale();
        let margin = (24.0 * scale).round() as i32;
        let snap_px = (28.0 * scale).round() as i32;
        let (pw, ph) = self.renderer.measure_toast(preview, scale)?;
        let (vx, vy, vw, vh) = virtual_rect(&monitors);
        let (vw, vh) = (vw.max(1), vh.max(1));

        // Position at the picker's virtual-screen origin, size the DIB, and
        // switch to the interactive style (no WS_EX_TRANSPARENT, still
        // WS_EX_NOACTIVATE | topmost | toolwindow | noredirect).
        self.surface.place_topmost(vx, vy, vw, vh);
        self.surface.set_ex_style(PICKER_ACTIVE_EX_STYLES);
        self.surface.show_no_activate();

        // Initial preview placement.
        let (mut px, mut py) = resolve_position(start, (pw, ph), &monitors, margin);
        let mut current = if start.anchor == ToastAnchor::Free {
            snap_position(px, py, pw, ph, &monitors, margin, snap_px).placement()
        } else {
            *start
        };
        px = resolve_position(&current, (pw, ph), &monitors, margin).0;
        py = resolve_position(&current, (pw, ph), &monitors, margin).1;

        let mut lmb_prev = false;
        let mut rmb_prev = false;
        let mut enter_prev = false;
        let mut esc_prev = false;
        let mut dragging = false;
        let mut grab_dx = pw / 2;
        let mut grab_dy = ph / 2;

        let outcome = loop {
            pump_thread_messages();
            let mut pt = POINT::default();
            let _ = unsafe { GetCursorPos(&mut pt) };
            let lmb = key_down(VK_LBUTTON);
            let rmb = key_down(VK_RBUTTON);
            let enter = key_down(VK_RETURN.0 as i32);
            let esc = key_down(VK_ESCAPE.0 as i32);

            if (esc && !esc_prev) || (rmb && !rmb_prev) {
                break PickerOutcome {
                    placement: *start,
                    confirmed: false,
                };
            }
            if enter && !enter_prev {
                break PickerOutcome {
                    placement: current,
                    confirmed: true,
                };
            }
            if lmb && !lmb_prev {
                dragging = true;
                // Grab the preview where it was pressed; if pressed elsewhere,
                // centre the preview on the pointer.
                if pt.x >= px && pt.x < px + pw && pt.y >= py && pt.y < py + ph {
                    grab_dx = pt.x - px;
                    grab_dy = pt.y - py;
                } else {
                    grab_dx = pw / 2;
                    grab_dy = ph / 2;
                }
            }
            if dragging && lmb {
                let raw_x = pt.x - grab_dx;
                let raw_y = pt.y - grab_dy;
                let s = snap_position(raw_x, raw_y, pw, ph, &monitors, margin, snap_px);
                current = s.placement();
                px = s.x;
                py = s.y;
            }
            if dragging && !lmb && lmb_prev {
                // Button released: confirm at the current (snapped) position.
                break PickerOutcome {
                    placement: current,
                    confirmed: true,
                };
            }
            lmb_prev = lmb;
            rmb_prev = rmb;
            enter_prev = enter;
            esc_prev = esc;

            self.paint(
                vx, vy, vw, vh, &monitors, preview, &current, px, py, pw, ph, scale,
            )?;
            std::thread::sleep(Duration::from_millis(8));
        };

        // Immediately restore click-through + non-activating style and hide.
        self.surface.set_ex_style(OVERLAY_EX_STYLES);
        self.surface.hide();
        Ok(outcome)
    }

    #[allow(clippy::too_many_arguments)]
    fn paint(
        &mut self,
        vx: i32,
        vy: i32,
        vw: i32,
        vh: i32,
        monitors: &[MonitorRect],
        preview: &ToastKind,
        current: &ToastPlacement,
        px: i32,
        py: i32,
        pw: i32,
        ph: i32,
        scale: f32,
    ) -> Result<(), OverlayError> {
        self.surface.resize(vw, vh)?;
        self.renderer.begin_frame(self.surface.dc(), vw, vh)?;
        let draw = self.draw_frame(
            vx, vy, vw, vh, monitors, preview, current, px, py, pw, ph, scale,
        );
        let end = self.renderer.end_frame();
        draw?;
        end?;
        self.surface.update(vx, vy, vw, vh)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_frame(
        &self,
        vx: i32,
        vy: i32,
        vw: i32,
        vh: i32,
        monitors: &[MonitorRect],
        preview: &ToastKind,
        current: &ToastPlacement,
        px: i32,
        py: i32,
        pw: i32,
        ph: i32,
        scale: f32,
    ) -> Result<(), OverlayError> {
        let r = &self.renderer;
        // Dim scrim over the whole virtual screen (#09090B at 45 %).
        r.fill_rect(0.0, 0.0, vw as f32, vh as f32, theme::rgba(theme::BG, 0.45))?;
        // Monitor outlines so multi-monitor layouts are obvious.
        for m in monitors {
            r.stroke_rr(
                (m.x - vx) as f32 + 2.0,
                (m.y - vy) as f32 + 2.0,
                (m.w - 4) as f32,
                (m.h - 4) as f32,
                10.0 * scale,
                theme::rgba(theme::VIOLET, 0.55),
                1.5 * scale,
            )?;
        }
        let lx = (px - vx) as f32;
        let ly = (py - vy) as f32;
        // Snap indicator: violet corner brackets around the snapped preview.
        if current.anchor != ToastAnchor::Free {
            let arm = 14.0 * scale;
            let thick = 2.0 * scale;
            let off = 5.0 * scale;
            let col = theme::rgba(theme::VIOLET, 0.95);
            let (x0, y0) = (lx - off, ly - off);
            let (x1, y1) = (lx + pw as f32 + off, ly + ph as f32 + off);
            // top-left
            r.fill_rect(x0, y0, arm, thick, col)?;
            r.fill_rect(x0, y0, thick, arm, col)?;
            // top-right
            r.fill_rect(x1 - arm, y0, arm, thick, col)?;
            r.fill_rect(x1 - thick, y0, thick, arm, col)?;
            // bottom-left
            r.fill_rect(x0, y1 - thick, arm, thick, col)?;
            r.fill_rect(x0, y1 - arm, thick, arm, col)?;
            // bottom-right
            r.fill_rect(x1 - arm, y1 - thick, arm, thick, col)?;
            r.fill_rect(x1 - thick, y1 - arm, thick, arm, col)?;
        }
        // Toast preview (full opacity, static).
        r.draw_toast(lx, ly, pw as f32, ph as f32, preview, scale, 1.0, 1.0)?;

        // Coordinate readout: "x, y  ·  Anchor" (tabular figures), just below
        // the preview (or above when it would clip off the bottom).
        let readout = format!("{}, {}  ·  {}", px, py, current.anchor.label());
        let (rw, rh) = r.measure_text(&readout, 13.0 * scale, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        let pad_x = 12.0 * scale;
        let pad_y = 7.0 * scale;
        let box_w = rw + pad_x * 2.0;
        let box_h = rh + pad_y * 2.0;
        let bx = (lx + (pw as f32 - box_w) * 0.5).clamp(8.0, (vw as f32 - box_w - 8.0).max(8.0));
        let mut by = ly + ph as f32 + 10.0 * scale;
        if by + box_h > vh as f32 - 12.0 {
            by = (ly - box_h - 10.0 * scale).max(8.0);
        }
        r.fill_rr(
            bx,
            by,
            box_w,
            box_h,
            8.0 * scale,
            theme::rgba(theme::SURFACE, 0.94),
        )?;
        r.draw_text(
            &readout,
            bx + pad_x,
            by + pad_y,
            13.0 * scale,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            theme::rgba(theme::TEXT, 1.0),
        )?;

        // Hint bar, bottom-centre.
        let hint = "Drag the toast to a corner or an edge  ·  release to save  ·  Esc to cancel";
        let (tw, th) = r.measure_text(hint, 13.0 * scale, DWRITE_FONT_WEIGHT_NORMAL)?;
        let hpad = 14.0 * scale;
        let hpady = 8.0 * scale;
        let hbw = tw + hpad * 2.0;
        let hbh = th + hpady * 2.0;
        let hbx = (vw as f32 - hbw) * 0.5;
        let hby = vh as f32 - hbh - 22.0 * scale;
        r.fill_rr(
            hbx,
            hby,
            hbw,
            hbh,
            hbh * 0.5,
            theme::rgba(theme::SURFACE, 0.92),
        )?;
        r.draw_text(
            hint,
            hbx + hpad,
            hby + hpady,
            13.0 * scale,
            DWRITE_FONT_WEIGHT_NORMAL,
            theme::rgba(theme::MUTED, 1.0),
        )?;
        Ok(())
    }
}

fn key_down(vk: i32) -> bool {
    // High bit set = key is currently down (GetAsyncKeyState works without focus).
    unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 }
}
