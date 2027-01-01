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

/// Launch `leapa-daemon.exe` (minimized, CREATE_NO_WINDOW) when the daemon pipe
/// is not up yet. Installer layout: sibling next to `Leapa.exe`; cargo dev
/// layout: `<repo>/target/{debug,release}/leapa-daemon.exe`. Config path can be
/// overridden with `LEAPA_DAEMON_CONFIG` (default `%LOCALAPPDATA%\app.leapa.desktop\leapa-config.json`).
fn ensure_daemon_running() {
    if std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(app_daemon::ipc::PIPE_NAME)
        .is_ok()
    {
        return;
    }
    let config = std::env::var_os("LEAPA_DAEMON_CONFIG")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::path::PathBuf::from("."))
                .join("app.leapa.desktop")
                .join("leapa-config.json")
        });
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("LEAPA_DAEMON_EXE") {
        candidates.push(std::path::PathBuf::from(p));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("leapa-daemon.exe"));
        // Cargo dev layout: src-tauri/target/<profile> -> <repo>/target/<profile>
        candidates.push(
            dir.join("..")
                .join("..")
                .join("..")
                .join("target")
                .join("debug")
                .join("leapa-daemon.exe"),
        );
        candidates.push(
            dir.join("..")
                .join("..")
                .join("..")
                .join("target")
                .join("release")
                .join("leapa-daemon.exe"),
        );
    }
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    for c in candidates {
        if c.is_file() {
            match std::process::Command::new(&c)
                .arg("--config")
                .arg(&config)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
            {
                Ok(_) => eprintln!(
                    "shell: started leapa-daemon ({}) with config {}",
                    c.display(),
                    config.display()
                ),
                Err(e) => eprintln!("shell: could not start leapa-daemon: {e}"),
            }
            return;
        }
    }
    eprintln!("shell: leapa-daemon.exe not found next to the app or in the dev target dir");
}
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            // Single-app lifecycle: opening Leapa starts the tray daemon if needed.
            ensure_daemon_running();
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
