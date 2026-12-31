//! Tauri shell: registers plugins, exposes typed IPC commands into the engine,
//! and forwards `IpcEvent`s to the UI. The editor window is destroyed on close
//! (not hidden) to keep the idle footprint small — see `tauri.conf.json` and the
//! window-state plugin filter that excludes overlays.

use core_types::{IpcCommand, IpcEvent};

/// Forward a typed command into the engine and return the resulting event.
/// Slice: dispatch into a shared `app_daemon::Daemon` behind a `tauri::State`.
#[tauri::command]
fn dispatch(cmd: IpcCommand) -> Result<Option<IpcEvent>, String> {
    // Scaffold: no live pipeline yet.
    let _ = cmd;
    Ok(None)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_store::Builder::default().build())
        .invoke_handler(tauri::generate_handler![dispatch])
        .run(tauri::generate_context!())
        .expect("error while running Leapa");
}
