//! Slice 3b: compact, hotkey-toggleable quick-settings panel (Obsidian Violet,
//! Direct2D layered surface, zero WebView2).
//!
//! Interaction model (non-blocking, fits `app-daemon`'s loop):
//! - `toggle(state, monitor)` / `open(state, monitor)` shows the panel at the
//!   top-right of `monitor` and strips `WS_EX_TRANSPARENT` (keeping
//!   `WS_EX_NOACTIVATE`, so a borderless game never loses focus).
//! - `poll(&mut on_command)` reads pointer / key state with `GetCursorPos` and
//!   `GetAsyncKeyState` (no message pump needed, no input synthesis), emits
//!   typed [`PanelCommand`]s and **only re-renders when something changed**
//!   (hover, press, click, state). When hidden, `poll` returns immediately
//!   without drawing: no idle repaint loop.
//! - Esc, the close button, or a click outside the panel dismisses it, emits
//!   `PanelCommand::CloseRequested`, and immediately restores
//!   `WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`.
//! - `close()` / `toggle()` let the caller's hotkey handler dismiss it too.

use core_types::BufferMode;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use crate::gfx::OverlayRenderer;
use crate::layout::{ToastAnchor, anchor_position};
use crate::panel_model::{
    BUFFER_MODES, FOOTER_NOTE, FRect, LABEL_SIZE, LOGICAL_PAD, PANEL_TITLE, PanelCommand,
    PanelControl, PanelLayout, PanelState, ReplayDuration, SMALL_SIZE, TITLE_SIZE, apply_control,
    buffer_label, panel_layout,
};
use crate::theme;
use crate::win::{self, LayeredSurface};
use crate::{OVERLAY_EX_STYLES, OverlayError, PANEL_ACTIVE_EX_STYLES, WS_EX_TRANSPARENT};

const VK_LBUTTON: i32 = 0x01;

/// The quick-settings panel window.
pub struct QuickPanel {
    surface: LayeredSurface,
    renderer: OverlayRenderer,
    visible: bool,
    state: PanelState,
    layout: PanelLayout,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    hover: Option<PanelControl>,
    pressed: Option<PanelControl>,
    lmb_prev: bool,
    esc_prev: bool,
}

impl QuickPanel {
    /// Create the hidden panel window + Direct2D/DirectWrite renderer.
    pub fn new() -> Result<Self, OverlayError> {
        let surface = LayeredSurface::new(OVERLAY_EX_STYLES, "Leapa quick settings")?;
        let renderer = OverlayRenderer::new()?;
        Ok(Self {
            surface,
            renderer,
            visible: false,
            state: PanelState::default(),
            layout: panel_layout(1.0),
            x: 0,
            y: 0,
            w: 1,
            h: 1,
            hover: None,
            pressed: None,
            lmb_prev: false,
            esc_prev: false,
        })
    }

    /// UI font family actually in use (`Inter` when installed, else `Segoe UI`).
    pub fn font_family(&self) -> &str {
        self.renderer.family()
    }

    /// Display font family actually in use (`Sora` when installed, else `Segoe UI`).
    pub fn display_family(&self) -> &str {
        self.renderer.display_family()
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// True while the window is click-through (`WS_EX_TRANSPARENT` set). Must
    /// be `false` while the panel is visible and `true` once dismissed.
    pub fn is_click_through_style(&self) -> bool {
        self.surface.ex_style() & WS_EX_TRANSPARENT != 0
    }

    /// True when the window at screen point `(x, y)` is NOT this panel.
    pub fn click_through_at(&self, x: i32, y: i32) -> bool {
        self.surface.click_through_at(x, y)
    }

    /// Current screen rectangle `(x, y, w, h)` of the panel while open.
    pub fn rect(&self) -> (i32, i32, i32, i32) {
        (self.x, self.y, self.w, self.h)
    }

    /// Raw `HWND` value (diagnostics/tests).
    pub fn hwnd_raw(&self) -> isize {
        self.surface.hwnd().0 as isize
    }

    /// State currently displayed by the panel.
    pub fn state(&self) -> &PanelState {
        &self.state
    }

    /// Open the panel at the top-right of `monitor` showing `state`, and make
    /// it interactive (strips `WS_EX_TRANSPARENT`, keeps `WS_EX_NOACTIVATE`).
    pub fn open(&mut self, state: &PanelState, monitor: usize) -> Result<(), OverlayError> {
        let monitors = win::monitor_rects();
        let scale = win::dpi_scale();
        let layout = panel_layout(scale);
        let w = layout.width.ceil() as i32;
        let h = layout.height.ceil() as i32;
        let margin = (24.0 * scale).round() as i32;
        let (x, y) = match monitors.get(monitor).or_else(|| monitors.first()) {
            Some(m) => anchor_position(ToastAnchor::TopRight, m, w, h, margin),
            None => (margin, margin),
        };
        self.layout = layout;
        self.x = x;
        self.y = y;
        self.w = w;
        self.h = h;
        self.state = state.clone();
        self.hover = None;
        self.pressed = None;
        // Snapshot edge detectors so a held button from before opening cannot
        // immediately dismiss or click the panel.
        self.lmb_prev = key_down(VK_LBUTTON);
        self.esc_prev = key_down(VK_ESCAPE.0 as i32);
        self.visible = true;

        self.surface.set_ex_style(PANEL_ACTIVE_EX_STYLES);
        self.render()?;
        self.surface.place_topmost(x, y, w, h);
        Ok(())
    }

    /// Hide the panel and immediately restore the click-through, non-activating
    /// overlay style.
    pub fn close(&mut self) {
        self.visible = false;
        self.hover = None;
        self.pressed = None;
        self.surface.hide();
        self.surface.set_ex_style(OVERLAY_EX_STYLES);
    }

    /// Hotkey behaviour: close when visible, open at `monitor` with `state`
    /// when hidden. Returns the new visibility.
    pub fn toggle(&mut self, state: &PanelState, monitor: usize) -> Result<bool, OverlayError> {
        if self.visible {
            self.close();
            Ok(false)
        } else {
            self.open(state, monitor)?;
            Ok(true)
        }
    }

    /// Update the displayed state (e.g. the daemon changed it elsewhere or
    /// confirmed a command). Re-renders only when visible and actually changed.
    pub fn set_state(&mut self, state: &PanelState) -> Result<(), OverlayError> {
        if &self.state != state {
            self.state = state.clone();
            if self.visible {
                self.render()?;
            }
        }
        Ok(())
    }

    /// Non-blocking input poll: hover / click / Esc / outside click. Emits
    /// typed commands through `on_command`, repaints only on change, and
    /// returns whether the panel is still visible. No-op (no drawing) when
    /// hidden — there is no continuous repaint loop.
    ///
    /// The caller keeps its own message pump (e.g. `WM_HOTKEY`): this function
    /// reads pointer / key state directly and does not touch the message queue.
    pub fn poll(&mut self, on_command: &mut dyn FnMut(PanelCommand)) -> bool {
        if !self.visible {
            return false;
        }
        let mut changed = false;

        let mut pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pt) };
        let lx = (pt.x - self.x) as f32;
        let ly = (pt.y - self.y) as f32;
        let inside = lx >= 0.0 && ly >= 0.0 && lx < self.layout.width && ly < self.layout.height;
        let hover = if inside {
            self.layout.control_at(lx, ly)
        } else {
            None
        };
        if hover != self.hover {
            self.hover = hover;
            changed = true;
        }

        let lmb = key_down(VK_LBUTTON);
        let esc = key_down(VK_ESCAPE.0 as i32);
        let esc_edge = esc && !self.esc_prev;
        let lmb_down = lmb && !self.lmb_prev;
        let lmb_up = !lmb && self.lmb_prev;
        self.esc_prev = esc;
        self.lmb_prev = lmb;

        if esc_edge {
            self.close();
            on_command(PanelCommand::CloseRequested);
            return false;
        }
        if lmb_down {
            match hover {
                // A press outside the panel dismisses it cleanly.
                None => {
                    self.close();
                    on_command(PanelCommand::CloseRequested);
                    return false;
                }
                Some(c) => {
                    self.pressed = Some(c);
                    changed = true;
                }
            }
        }
        if lmb_up && let Some(p) = self.pressed.take() {
            changed = true;
            // A click counts only when the button is released on the same control.
            if hover == Some(p) {
                if p == PanelControl::Close {
                    self.close();
                    on_command(PanelCommand::CloseRequested);
                    return false;
                }
                let (new_state, cmd) = apply_control(&self.state, p);
                self.state = new_state;
                if let Some(c) = cmd {
                    on_command(c);
                }
            }
        }

        if changed && self.render().is_err() {
            self.close();
            return false;
        }
        self.visible
    }

    // --- rendering ---------------------------------------------------------

    fn render(&mut self) -> Result<(), OverlayError> {
        let w = self.w;
        let h = self.h;
        // Resize the DIB BEFORE binding D2D: on the first frame the memory DC has
        // no bitmap yet, and drawing into it would push an all-transparent surface
        // (layered windows hit-test by pixel alpha, so the panel would be
        // invisible AND click-through to WindowFromPoint).
        self.surface.resize(w, h)?;
        self.renderer.begin_frame(self.surface.dc(), w, h)?;
        let draw = self.draw_panel();
        let end = self.renderer.end_frame();
        draw?;
        end?;
        self.surface.update(self.x, self.y, w, h)
    }

    fn draw_panel(&self) -> Result<(), OverlayError> {
        let l = &self.layout;
        let r = &self.renderer;
        let s = l.scale;
        let w = l.width;
        let h = l.height;

        // Panel body: surface #111114, radius 16, hairline #27272A border.
        r.fill_rr(0.0, 0.0, w, h, 16.0 * s, theme::rgba(theme::SURFACE, 1.0))?;
        r.stroke_rr(
            0.5 * s,
            0.5 * s,
            w - s,
            h - s,
            16.0 * s,
            theme::rgba(theme::BORDER, 1.0),
            1.0 * s,
        )?;

        // Header: "Leapa" in the display face (Sora -> Segoe UI fallback) + ×.
        r.draw_text_fam(
            PANEL_TITLE,
            l.title_pos.0,
            l.title_pos.1,
            TITLE_SIZE * s,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            theme::rgba(theme::TEXT, 1.0),
            true,
        )?;
        if self.hover == Some(PanelControl::Close) {
            r.fill_rr(
                l.close.x,
                l.close.y,
                l.close.w,
                l.close.h,
                8.0 * s,
                theme::rgba(theme::PANEL, 1.0),
            )?;
        }
        let close_glyph = "\u{00D7}";
        let (gw, gh) = r.measure_text(close_glyph, 18.0 * s, DWRITE_FONT_WEIGHT_NORMAL)?;
        let close_color = if self.hover == Some(PanelControl::Close) {
            theme::TEXT
        } else {
            theme::MUTED
        };
        r.draw_text(
            close_glyph,
            l.close.x + (l.close.w - gw) * 0.5,
            l.close.y + (l.close.h - gh) * 0.5,
            18.0 * s,
            DWRITE_FONT_WEIGHT_NORMAL,
            theme::rgba(close_color, 1.0),
        )?;

        // Hairline dividers.
        r.fill_rect(
            l.divider_header.x,
            l.divider_header.y,
            l.divider_header.w,
            1.0 * s,
            theme::rgba(theme::BORDER, 1.0),
        )?;
        r.fill_rect(
            l.footer_divider.x,
            l.footer_divider.y,
            l.footer_divider.w,
            1.0 * s,
            theme::rgba(theme::BORDER, 1.0),
        )?;

        // Toggle rows.
        let st = &self.state;
        self.draw_row(
            l.replay_row,
            l.replay_switch,
            "Replay",
            if st.replay_enabled { "On" } else { "Off" },
            st.replay_enabled,
            PanelControl::ReplayToggle,
        )?;
        r.draw_text(
            "Capture",
            l.capture_label.0,
            l.capture_label.1,
            SMALL_SIZE * s,
            DWRITE_FONT_WEIGHT_MEDIUM,
            theme::rgba(theme::MUTED, 1.0),
        )?;
        self.draw_row(
            l.desktop_row,
            l.desktop_switch,
            "Desktop capture",
            if st.desktop_capture { "On" } else { "Off" },
            st.desktop_capture,
            PanelControl::DesktopToggle,
        )?;
        self.draw_row(
            l.game_row,
            l.game_switch,
            "Game capture",
            if st.game_capture { "On" } else { "Off" },
            st.game_capture,
            PanelControl::GameToggle,
        )?;
        self.draw_row(
            l.mic_row,
            l.mic_switch,
            "Microphone",
            if st.mic_muted { "Muted" } else { "On" },
            !st.mic_muted,
            PanelControl::MicToggle,
        )?;

        // Replay length selector.
        r.draw_text(
            "Replay length",
            l.duration_label.0,
            l.duration_label.1,
            SMALL_SIZE * s,
            DWRITE_FONT_WEIGHT_MEDIUM,
            theme::rgba(theme::MUTED, 1.0),
        )?;
        let dur_labels: Vec<&str> = ReplayDuration::ALL.iter().map(|d| d.label()).collect();
        let dur_controls: Vec<PanelControl> = ReplayDuration::ALL
            .iter()
            .map(|d| PanelControl::Duration(*d))
            .collect();
        let dur_selected = ReplayDuration::ALL
            .iter()
            .position(|d| *d == st.replay_duration)
            .unwrap_or(1);
        self.draw_segments(
            l.duration_seg,
            &l.duration_cells,
            &dur_labels,
            &dur_controls,
            dur_selected,
        )?;

        // Buffer mode selector.
        r.draw_text(
            "Buffer mode",
            l.buffer_label.0,
            l.buffer_label.1,
            SMALL_SIZE * s,
            DWRITE_FONT_WEIGHT_MEDIUM,
            theme::rgba(theme::MUTED, 1.0),
        )?;
        let buf_labels: Vec<&str> = BUFFER_MODES.iter().map(|m| buffer_label(*m)).collect();
        let buf_controls: Vec<PanelControl> = BUFFER_MODES
            .iter()
            .map(|m| PanelControl::Buffer(*m))
            .collect();
        let buf_selected = BUFFER_MODES
            .iter()
            .position(|m| *m == st.buffer_mode)
            .unwrap_or(0);
        self.draw_segments(
            l.buffer_seg,
            &l.buffer_cells,
            &buf_labels,
            &buf_controls,
            buf_selected,
        )?;

        // Subtle footer note.
        let (fw, _fh) = r.measure_text(FOOTER_NOTE, SMALL_SIZE * s, DWRITE_FONT_WEIGHT_NORMAL)?;
        r.draw_text(
            FOOTER_NOTE,
            l.footer_center.0 - fw * 0.5,
            l.footer_center.1,
            SMALL_SIZE * s,
            DWRITE_FONT_WEIGHT_NORMAL,
            theme::rgba(theme::MUTED, 1.0),
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_row(
        &self,
        row: FRect,
        switch: FRect,
        label: &str,
        value: &str,
        on: bool,
        control: PanelControl,
    ) -> Result<(), OverlayError> {
        let r = &self.renderer;
        let s = self.layout.scale;
        let pressed = self.pressed == Some(control);
        if self.hover == Some(control) || pressed {
            let bg = if pressed {
                theme::PRESSED
            } else {
                theme::PANEL
            };
            r.fill_rr(row.x, row.y, row.w, row.h, 10.0 * s, theme::rgba(bg, 1.0))?;
        }
        let content_x = LOGICAL_PAD * s;
        let (lw, lh) = r.measure_text(label, LABEL_SIZE * s, DWRITE_FONT_WEIGHT_MEDIUM)?;
        let _ = lw;
        r.draw_text(
            label,
            content_x,
            row.y + (row.h - lh) * 0.5,
            LABEL_SIZE * s,
            DWRITE_FONT_WEIGHT_MEDIUM,
            theme::rgba(theme::TEXT, 1.0),
        )?;

        // Value text right-aligned just before the switch.
        let (vw, vh) = r.measure_text(value, SMALL_SIZE * s, DWRITE_FONT_WEIGHT_NORMAL)?;
        r.draw_text(
            value,
            switch.x - 10.0 * s - vw,
            row.y + (row.h - vh) * 0.5,
            SMALL_SIZE * s,
            DWRITE_FONT_WEIGHT_NORMAL,
            theme::rgba(theme::MUTED, 1.0),
        )?;

        // Switch: 40×22 track, 16 px knob; violet when on, hairline grey when off.
        let track_color = if on { theme::VIOLET } else { theme::BORDER };
        r.fill_rr(
            switch.x,
            switch.y,
            switch.w,
            switch.h,
            switch.h * 0.5,
            theme::rgba(track_color, 1.0),
        )?;
        let knob_r = (switch.h - 6.0 * s) * 0.5;
        let knob_cx = if on {
            switch.right() - 3.0 * s - knob_r
        } else {
            switch.x + 3.0 * s + knob_r
        };
        let knob_cy = switch.y + switch.h * 0.5;
        let knob_color = if on { theme::TEXT } else { theme::MUTED };
        r.fill_circle(knob_cx, knob_cy, knob_r, theme::rgba(knob_color, 1.0))?;
        Ok(())
    }

    fn draw_segments(
        &self,
        container: FRect,
        cells: &[FRect],
        labels: &[&str],
        controls: &[PanelControl],
        selected: usize,
    ) -> Result<(), OverlayError> {
        let r = &self.renderer;
        let s = self.layout.scale;
        // Segmented-control track (#18181D, radius 8).
        r.fill_rr(
            container.x,
            container.y,
            container.w,
            container.h,
            8.0 * s,
            theme::rgba(theme::PANEL, 1.0),
        )?;
        for i in 0..cells.len() {
            let cell = cells[i];
            let hovered = self.hover == Some(controls[i]);
            let is_sel = i == selected;
            if is_sel {
                r.fill_rr(
                    cell.x,
                    cell.y,
                    cell.w,
                    cell.h,
                    6.0 * s,
                    theme::rgba(theme::VIOLET, 1.0),
                )?;
            } else if hovered {
                r.fill_rr(
                    cell.x,
                    cell.y,
                    cell.w,
                    cell.h,
                    6.0 * s,
                    theme::rgba(theme::BORDER, 1.0),
                )?;
            }
            let color = if is_sel {
                theme::rgba(theme::BG, 1.0)
            } else if hovered {
                theme::rgba(theme::TEXT, 1.0)
            } else {
                theme::rgba(theme::MUTED, 1.0)
            };
            let weight = if is_sel {
                DWRITE_FONT_WEIGHT_SEMI_BOLD
            } else {
                DWRITE_FONT_WEIGHT_MEDIUM
            };
            let (tw, th) = r.measure_text(labels[i], SMALL_SIZE * s, weight)?;
            r.draw_text(
                labels[i],
                cell.x + (cell.w - tw) * 0.5,
                cell.y + (cell.h - th) * 0.5,
                SMALL_SIZE * s,
                weight,
                color,
            )?;
        }
        Ok(())
    }
}

fn key_down(vk: i32) -> bool {
    // High bit set = key is currently down (GetAsyncKeyState works without focus).
    unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 }
}

/// Convenience mapping helper for the daemon: a `PanelCommand`'s buffer mode /
/// duration in seconds, for callers that only need the plain values.
pub fn command_seconds(cmd: &PanelCommand) -> Option<u32> {
    match cmd {
        PanelCommand::SetReplayDuration(d) => Some(d.seconds()),
        _ => None,
    }
}

/// Convenience mapping helper: buffer mode carried by a `PanelCommand`, if any.
pub fn command_buffer_mode(cmd: &PanelCommand) -> Option<BufferMode> {
    match cmd {
        PanelCommand::SetBufferMode(m) => Some(*m),
        _ => None,
    }
}
