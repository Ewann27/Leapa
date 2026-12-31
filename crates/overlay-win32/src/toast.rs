//! The clip-saved / status toast window (always click-through).

use std::time::Instant;

use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};

use crate::gfx::OverlayRenderer;
use crate::layout::{ToastKind, ToastPlacement, resolve_position, toast_animation};
use crate::win::{self, LayeredSurface};
use crate::{OVERLAY_EX_STYLES, OverlayError, WS_EX_TRANSPARENT};

/// A layered, topmost, click-through toast window (no WebView2, no focus).
pub struct ToastWindow {
    surface: LayeredSurface,
    renderer: OverlayRenderer,
    kind: Option<ToastKind>,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    scale: f32,
    shown_at: Instant,
    duration_ms: u32,
    visible: bool,
}

impl ToastWindow {
    /// Create the hidden layered window + Direct2D/DirectWrite renderer.
    pub fn new() -> Result<Self, OverlayError> {
        let surface = LayeredSurface::new(OVERLAY_EX_STYLES, "Leapa toast")?;
        let renderer = OverlayRenderer::new()?;
        Ok(Self {
            surface,
            renderer,
            kind: None,
            x: 0,
            y: 0,
            w: 1,
            h: 1,
            scale: 1.0,
            shown_at: Instant::now(),
            duration_ms: 0,
            visible: false,
        })
    }

    /// Font family actually used for the HUD text (`Inter` or fallback `Segoe UI`).
    pub fn font_family(&self) -> &str {
        self.renderer.family()
    }

    /// Raise `kind` at `placement` (corner/edge anchor on a monitor, or a free
    /// `(x, y)` position), animate the confirmation pulse and auto-fade after
    /// `duration_ms` (0 = kind's default).
    pub fn show(
        &mut self,
        kind: &ToastKind,
        placement: &ToastPlacement,
        duration_ms: u32,
    ) -> Result<(), OverlayError> {
        let monitors = win::monitor_rects();
        let scale = win::dpi_scale();
        let (w, h) = self.renderer.measure_toast(kind, scale)?;
        let margin = (24.0 * scale).round() as i32;
        let (x, y) = resolve_position(placement, (w, h), &monitors, margin);

        self.kind = Some(kind.clone());
        self.x = x;
        self.y = y;
        self.w = w;
        self.h = h;
        self.scale = scale;
        self.duration_ms = if duration_ms == 0 {
            kind.default_duration_ms()
        } else {
            duration_ms
        };
        self.shown_at = Instant::now();
        self.visible = true;

        let anim = toast_animation(0, self.duration_ms);
        self.paint(anim.alpha, anim.pulse)?;
        self.surface.show_no_activate();
        Ok(())
    }

    /// Hide immediately.
    pub fn hide(&mut self) {
        self.visible = false;
        self.kind = None;
        self.surface.hide();
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Current screen rectangle `(x, y, w, h)` of the toast.
    pub fn rect(&self) -> (i32, i32, i32, i32) {
        (self.x, self.y, self.w, self.h)
    }

    /// Advance the animation one step: repaint the pill (pulse + fade) and hide
    /// it when `duration_ms` has elapsed. Returns whether it is still visible.
    pub fn tick(&mut self) -> bool {
        if !self.visible {
            return false;
        }
        let elapsed = self.shown_at.elapsed().as_millis().min(u32::MAX as u128) as u32;
        if elapsed >= self.duration_ms {
            self.hide();
            return false;
        }
        let anim = toast_animation(elapsed, self.duration_ms);
        if let Err(e) = self.paint(anim.alpha, anim.pulse) {
            // A failed frame must never take the daemon down; hide quietly.
            let _ = e;
            self.hide();
            return false;
        }
        true
    }

    /// Pump thread messages and advance the animation. Returns visibility.
    pub fn pump(&mut self) -> bool {
        pump_thread_messages();
        self.tick()
    }

    /// True when the HWND itself has `WS_EX_TRANSPARENT` (clicks pass through).
    pub fn is_click_through_style(&self) -> bool {
        self.surface.ex_style() & WS_EX_TRANSPARENT != 0
    }

    /// True when the window at screen point `(x, y)` is NOT this toast (so a
    /// click there lands on whatever is underneath).
    pub fn click_through_at(&self, x: i32, y: i32) -> bool {
        self.surface.click_through_at(x, y)
    }

    /// Raw `HWND` value (for diagnostics/tests).
    pub fn hwnd_raw(&self) -> isize {
        self.surface.hwnd().0 as isize
    }

    fn paint(&mut self, alpha: f32, pulse: f32) -> Result<(), OverlayError> {
        let w = self.w;
        let h = self.h;
        self.surface.resize(w, h)?;
        self.renderer.begin_frame(self.surface.dc(), w, h)?;
        let draw = match &self.kind {
            Some(kind) => self
                .renderer
                .draw_toast(0.0, 0.0, w as f32, h as f32, kind, self.scale, alpha, pulse),
            None => Ok(()),
        };
        let end = self.renderer.end_frame();
        draw?;
        end?;
        self.surface.update(self.x, self.y, w, h)
    }
}

/// Drain and dispatch every pending message on the calling thread (keeps the
/// Win32 queue healthy; the HUD itself is polled, not message-driven).
pub(crate) fn pump_thread_messages() {
    let mut msg = MSG::default();
    while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
