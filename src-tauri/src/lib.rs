//! Tauri shell (Slice 4a): registers the named-pipe bridge to `leapa-daemon`,
//! exposes typed IPC commands to the React UI, and forwards every daemon
//! `IpcEvent` to the webview on `leapa://event`.
//!
//! Destroy-on-close: closing the editor window destroys it (never hides it to
//! a tray) and exits the shell process, so zero WebView2 processes remain; the
//! daemon tray stays the single resident process while recording.

mod bridge;
mod clips;

use std::sync::Arc;

use bridge::{Bridge, DaemonState, EVENT_NAME};
use core_types::{EncoderCapsDto, IpcCommand};
use tauri::{Emitter, Manager, State};

/// Latest link + daemon state for the UI (polled for connection changes).
#[tauri::command]
fn daemon_state(bridge: State<'_, Arc<Bridge>>) -> DaemonState {
    bridge.state()
}

/// Hardware video-encoder capabilities for the Settings codec selector
/// (H.264 / HEVC / AV1 as advertised by the GPU via `MFTEnumEx`).
#[tauri::command]
fn encoder_caps() -> EncoderCapsDto {
    let caps = encoder_mft::detect_encoder_caps();
    EncoderCapsDto {
        h264: caps.h264,
        hevc: caps.hevc,
        av1: caps.av1,
        any_hardware: caps.any_hardware,
    }
}

/// Forward a typed command into the running daemon over the named pipe.
#[tauri::command]
fn dispatch(cmd: IpcCommand, bridge: State<'_, Arc<Bridge>>) -> Result<(), String> {
    bridge.dispatch(&cmd)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let bridge = Bridge::new(app_daemon::ipc::PIPE_NAME);
            let handle = app.handle().clone();
            bridge::spawn_reader(bridge.clone(), move |evt| {
                if let Err(e) = handle.emit(EVENT_NAME, &evt) {
                    eprintln!("shell: emit {EVENT_NAME} failed: {e}");
                }
            });
            app.manage(bridge);
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.show();
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::Destroyed = event {
                window.app_handle().exit(0);
            }
        })
        .invoke_handler(tauri::generate_handler![
            daemon_state,
            dispatch,
            encoder_caps,
            clips::clip_thumbnail,
            clips::copy_clip_to_clipboard
        ])
        .run(tauri::generate_context!())
        .expect("error while running Leapa");
}
