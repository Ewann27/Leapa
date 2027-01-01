//! Visual + interaction probe for Slice 3b: the safe borderless quick-settings
//! panel (Obsidian Violet, Direct2D layered surface, zero WebView2).
//!
//! Run:
//!   cargo run -p overlay-win32 --example panel_probe
//!   cargo run -p overlay-win32 --example panel_probe -- --open-now
//!
//! With a hotkey registered (default `ctrl+alt+q`, change with `--hotkey`):
//! press it to open the panel; press it again, press Esc, click the × button,
//! or click outside the panel to dismiss it. Every control click prints the
//! typed `PanelCommand` and the resulting state. `--open-now` opens the panel
//! immediately and exits after it is dismissed.

use std::time::Duration;

use overlay_win32::{PanelCommand, PanelState, QuickPanel};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PM_REMOVE, PeekMessageW, WM_HOTKEY,
};

const HOTKEY_ID: i32 = 0x4c51;

fn state_line(s: &PanelState) -> String {
    format!(
        "replay={} desktop={} game={} mic={} duration={}s buffer={:?}",
        s.replay_enabled,
        s.desktop_capture,
        s.game_capture,
        if s.mic_muted { "muted" } else { "on" },
        s.replay_duration.seconds(),
        s.buffer_mode
    )
}

/// What `app-daemon` (Slice 3c) will do with each command: here we just mirror
/// the panel's optimistic local state so the probe prints consistent state.
fn apply(state: &mut PanelState, cmd: &PanelCommand) {
    match cmd {
        PanelCommand::SetReplayEnabled(v) => state.replay_enabled = *v,
        PanelCommand::SetDesktopCapture(v) => state.desktop_capture = *v,
        PanelCommand::SetGameCapture(v) => state.game_capture = *v,
        PanelCommand::SetMicMuted(v) => state.mic_muted = *v,
        PanelCommand::SetReplayDuration(d) => state.replay_duration = *d,
        PanelCommand::SetBufferMode(m) => state.buffer_mode = *m,
        PanelCommand::CloseRequested => {}
    }
}

fn print_open(panel: &QuickPanel) {
    let (x, y, w, h) = panel.rect();
    let (cx, cy) = (x + w / 2, y + h / 2);
    println!(
        "panel opened: rect=({x}, {y}, {w}x{h})  visible={}  click_through_style={} (false = interactive)  click_through_at_center={} (false = interactive)  hwnd=0x{:x}",
        panel.is_visible(),
        panel.is_click_through_style(),
        panel.click_through_at(cx, cy),
        panel.hwnd_raw()
    );
}

fn print_closed(panel: &QuickPanel, how: &str) {
    let (x, y, w, h) = panel.rect();
    let (cx, cy) = (x + w / 2, y + h / 2);
    println!(
        "panel dismissed ({how}): visible={}  click_through_style={} (true = click-through restored)  click_through_at_center={}",
        panel.is_visible(),
        panel.is_click_through_style(),
        panel.click_through_at(cx, cy)
    );
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let open_now = args.iter().any(|a| a == "--open-now");
    let hotkey = args
        .iter()
        .position(|a| a == "--hotkey")
        .and_then(|i| args.get(i + 1).cloned())
        .unwrap_or_else(|| "ctrl+alt+q".into());

    let mut panel = QuickPanel::new()?;
    let mut state = PanelState::default();
    println!("=== leapa quick-settings panel probe ===");
    println!(
        "fonts: ui={}  display={}  (missing brand fonts fall back to Segoe UI)",
        panel.font_family(),
        panel.display_family()
    );
    println!("state: {}", state_line(&state));
    println!(
        "panel idle: visible={}  click_through_style={}  hwnd=0x{:x}",
        panel.is_visible(),
        panel.is_click_through_style(),
        panel.hwnd_raw()
    );

    // Prime the thread message queue so RegisterHotKey can post WM_HOTKEY here.
    let mut prime = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut prime, None, 0, 0, PM_REMOVE);
    }
    let hotkey_ok = match os_win::register_hotkey(None, HOTKEY_ID, &hotkey) {
        Ok(()) => {
            println!("hotkey: '{hotkey}' toggles the panel");
            true
        }
        Err(e) => {
            println!("hotkey: '{hotkey}' registration failed ({e}) — only --open-now works");
            false
        }
    };

    let mut first_open = open_now;
    loop {
        if first_open {
            first_open = false;
            panel.open(&state, 0)?;
            print_open(&panel);
        }
        if !panel.is_visible() {
            if !hotkey_ok {
                println!("no hotkey and not opened with --open-now; exiting");
                break;
            }
            // Hidden: block on the message queue — zero CPU, zero repaints.
            let mut msg = MSG::default();
            let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if r.0 <= 0 {
                break;
            }
            if msg.message == WM_HOTKEY && msg.wParam.0 as i32 == HOTKEY_ID {
                panel.open(&state, 0)?;
                print_open(&panel);
            }
            continue;
        }

        // Visible: handle a hotkey toggle, then poll the panel for input.
        let mut msg = MSG::default();
        let mut hotkey_toggle = false;
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_HOTKEY && msg.wParam.0 as i32 == HOTKEY_ID {
                    hotkey_toggle = true;
                }
            }
        }
        if hotkey_toggle {
            panel.close();
            print_closed(&panel, "hotkey");
            if open_now || !hotkey_ok {
                break;
            }
            continue;
        }

        let mut commands: Vec<PanelCommand> = Vec::new();
        let still_visible = panel.poll(&mut |cmd| commands.push(cmd));
        for cmd in &commands {
            println!("  command: {cmd:?}");
            apply(&mut state, cmd);
            println!("  state: {}", state_line(&state));
        }
        if !still_visible {
            print_closed(&panel, "esc / close button / outside click");
            if open_now || !hotkey_ok {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(12));
    }

    if hotkey_ok {
        os_win::unregister_hotkey(None, HOTKEY_ID);
    }
    println!("final state: {}", state_line(&state));
    println!(
        "click_through_style_restored={}  interactive_now={}",
        panel.is_click_through_style(),
        !panel.is_click_through_style()
    );
    println!("PANEL_PROBE_OK");
    Ok(())
}
