//! Named-pipe IPC boundary for the lazy-created Phase 4 UI (Slice 3c).
//!
//! - Pipe: `\\.\pipe\leapa-daemon` (byte stream, newline-delimited JSON).
//! - Client → daemon: one `core_types::IpcCommand` JSON object per line.
//! - Daemon → client: `core_types::IpcEvent` JSON lines. On attach the server
//!   first sends `IpcEvent::Snapshot` (stats + clips + settings), then live
//!   events (`Stats` about once per second, `ClipSaved`, `Error`, ...).
//! - Multiple sequential clients are supported (the UI may close and reopen);
//!   events that occur while nobody is attached are folded into the next
//!   snapshot.

use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use core_types::{DaemonSnapshot, IpcCommand, IpcEvent};
use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, HANDLE};
use windows::Win32::Storage::FileSystem::{PIPE_ACCESS_DUPLEX, ReadFile, WriteFile};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, NAMED_PIPE_MODE, PIPE_READMODE_BYTE,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, PeekNamedPipe,
};
use windows::core::PCWSTR;

/// Default daemon pipe name.
pub const PIPE_NAME: &str = r"\\.\pipe\leapa-daemon";

/// Spawn the pipe-server thread. `snapshot` is read on every client attach;
/// `cmd_tx` carries parsed commands to the daemon loop; `evt_rx` carries
/// daemon events to forward to the attached client.
pub fn spawn_pipe_server(
    pipe_name: &str,
    snapshot: Arc<Mutex<DaemonSnapshot>>,
    cmd_tx: Sender<IpcCommand>,
    evt_rx: Receiver<IpcEvent>,
) -> JoinHandle<()> {
    let name = pipe_name.to_string();
    thread::Builder::new()
        .name("leapa-ipc".into())
        .spawn(move || server_loop(&name, snapshot, cmd_tx, evt_rx))
        .expect("spawn leapa-ipc thread")
}

fn server_loop(
    pipe_name: &str,
    snapshot: Arc<Mutex<DaemonSnapshot>>,
    cmd_tx: Sender<IpcCommand>,
    evt_rx: Receiver<IpcEvent>,
) {
    let wide: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();
    loop {
        let pipe: HANDLE = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                NAMED_PIPE_MODE(PIPE_TYPE_BYTE.0 | PIPE_READMODE_BYTE.0 | PIPE_WAIT.0),
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                None,
            )
        };
        if pipe.is_invalid() {
            // Pipe name unavailable — retry shortly instead of spinning.
            thread::sleep(Duration::from_millis(500));
            continue;
        }
        // Wait for a client. ERROR_PIPE_CONNECTED means it connected first.
        let connected = unsafe {
            match ConnectNamedPipe(pipe, None) {
                Ok(()) => true,
                Err(e) => e.code() == ERROR_PIPE_CONNECTED.to_hresult(),
            }
        };
        if !connected {
            unsafe {
                let _ = CloseHandle(pipe);
            }
            thread::sleep(Duration::from_millis(100));
            continue;
        }

        // Fresh client: drop stale events (the snapshot already reflects state).
        while evt_rx.try_recv().is_ok() {}
        let snap = {
            let guard = match snapshot.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            IpcEvent::Snapshot(Box::new(guard.clone()))
        };
        if write_line(pipe, &snap).is_err() {
            cleanup(pipe);
            continue;
        }

        let mut inbuf: Vec<u8> = Vec::new();
        'conn: loop {
            // Forward queued daemon events.
            loop {
                match evt_rx.try_recv() {
                    Ok(evt) => {
                        if write_line(pipe, &evt).is_err() {
                            break 'conn;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => break 'conn,
                }
            }
            // Read available client bytes.
            let mut avail = 0u32;
            if unsafe { PeekNamedPipe(pipe, None, 0, None, Some(&mut avail), None) }.is_err() {
                break 'conn;
            }
            if avail > 0 {
                let mut tmp = vec![0u8; avail.min(64 * 1024) as usize];
                let mut read = 0u32;
                if unsafe { ReadFile(pipe, Some(&mut tmp), Some(&mut read), None) }.is_err() {
                    break 'conn;
                }
                tmp.truncate(read as usize);
                inbuf.extend_from_slice(&tmp);
                while let Some(pos) = inbuf.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = inbuf.drain(..=pos).collect();
                    let text = String::from_utf8_lossy(&line).trim().to_string();
                    if text.is_empty() {
                        continue;
                    }
                    match serde_json::from_str::<IpcCommand>(&text) {
                        Ok(cmd) => {
                            let _ = cmd_tx.send(cmd);
                        }
                        Err(e) => {
                            let err = IpcEvent::Error {
                                code: "ipc_parse".into(),
                                message: format!("bad IpcCommand JSON: {e}"),
                            };
                            let _ = write_line(pipe, &err);
                        }
                    }
                }
            } else {
                thread::sleep(Duration::from_millis(25));
            }
        }
        cleanup(pipe);
    }
}

fn cleanup(pipe: HANDLE) {
    unsafe {
        let _ = DisconnectNamedPipe(pipe);
        let _ = CloseHandle(pipe);
    }
}

fn write_line(pipe: HANDLE, evt: &IpcEvent) -> Result<(), ()> {
    let mut text = serde_json::to_string(evt).map_err(|_| ())?;
    text.push('\n');
    let bytes = text.as_bytes();
    let mut off = 0usize;
    while off < bytes.len() {
        let mut written = 0u32;
        unsafe { WriteFile(pipe, Some(&bytes[off..]), Some(&mut written), None) }
            .map_err(|_| ())?;
        if written == 0 {
            return Err(());
        }
        off += written as usize;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Client helper: connect to `pipe_name` with std file IO, read lines.
    pub(crate) fn connect(pipe_name: &str) -> std::io::Result<std::fs::File> {
        // std::fs::OpenOptions opens \\.\pipe\name with CreateFileW.
        for _ in 0..100 {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(pipe_name)
            {
                Ok(f) => return Ok(f),
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(pipe_name)
    }

    #[test]
    fn pipe_server_roundtrip_snapshot_command_and_event() {
        use core_types::{BufferMode, DaemonSnapshot, DaemonStats};
        use std::io::{BufRead, BufReader, Write};

        let pipe_name = format!(r"\\.\pipe\leapa-test-{}", std::process::id());
        let stats = DaemonStats {
            replay_enabled: true,
            desktop_capture: true,
            game_capture: true,
            mic_muted: false,
            replay_duration_secs: 30,
            buffer_mode: BufferMode::Ram,
            fps: 30.0,
            segments: 0,
            buffered_seconds: 0.0,
            buffer_bytes: 0,
            app_memory_bytes: 0,
            clips_count: 0,
            clips_bytes: 0,
            webview2_children: 0,
            encoder: "test".into(),
            audio_tracks: vec!["MICROPHONE gain 100%".into()],
        };
        let snapshot = Arc::new(Mutex::new(DaemonSnapshot {
            stats,
            clips: vec![],
            settings: serde_json::json!({"theme_id": "obsidian-violet"}),
            hotkey_status: vec![],
        }));
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<IpcCommand>();
        let (evt_tx, evt_rx) = std::sync::mpsc::channel::<IpcEvent>();
        let handle = spawn_pipe_server(&pipe_name, snapshot, cmd_tx, evt_rx);

        let stream = connect(&pipe_name).expect("connect to test pipe");
        let mut writer = stream.try_clone().expect("clone pipe handle");
        let mut reader = BufReader::new(stream);

        // First line = snapshot.
        let mut line = String::new();
        reader.read_line(&mut line).expect("read snapshot line");
        let evt: IpcEvent = serde_json::from_str(&line).expect("snapshot JSON");
        assert!(matches!(evt, IpcEvent::Snapshot(_)), "got {evt:?}");

        // Send a command (JSON line) → daemon side receives it.
        let cmd = IpcCommand::SaveClip;
        writeln!(writer, "{}", serde_json::to_string(&cmd).unwrap()).unwrap();
        writer.flush().unwrap();
        let got = cmd_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("server should forward command");
        assert_eq!(got, cmd);

        // Malformed line → Error event, connection stays up.
        writeln!(writer, "{{not json").unwrap();
        writer.flush().unwrap();
        line.clear();
        reader.read_line(&mut line).expect("read error event");
        let evt: IpcEvent = serde_json::from_str(&line).unwrap();
        assert!(matches!(evt, IpcEvent::Error { ref code, .. } if code == "ipc_parse"));

        // Daemon event forwarded to the attached client.
        evt_tx
            .send(IpcEvent::BufferState {
                recording: true,
                seconds_buffered: 12,
            })
            .unwrap();
        line.clear();
        reader.read_line(&mut line).expect("read forwarded event");
        let evt: IpcEvent = serde_json::from_str(&line).unwrap();
        assert_eq!(
            evt,
            IpcEvent::BufferState {
                recording: true,
                seconds_buffered: 12
            }
        );

        drop(reader);
        drop(writer);
        drop(evt_tx);
        // Server thread loops forever for new clients; this test only checks the
        // protocol, so just leak the thread (detached) after the assertions.
        drop(handle);
    }
}
