//! # app-daemon
//! Headless orchestration service (Phase 3, Slice 3c): persistent JSON config,
//! hard-disk storage quota cleaner, Windows system-tray icon, unified
//! capture/audio/encode/ring/overlay engine (`engine`), and a typed named-pipe
//! IPC boundary (`ipc`) for the lazy-created Phase 4 Tauri UI.
//!
//! Zero WebView2: the daemon never creates a WebView2 process;
//! [`engine::webview2_children_of_self`] must report 0 while it runs.

pub mod autostart;
pub mod chime;
pub mod config;
pub mod devices;
pub mod engine;
pub mod ipc;
pub mod pairing;
pub mod quota;
pub mod tray;

use core_types::{IpcCommand, IpcEvent};

/// Top-level daemon state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    Buffering,
    Recording,
    Processing,
    Error,
}

impl State {
    /// Legal transitions (pure, tested now). Anything else is rejected.
    pub fn can_go_to(self, next: State) -> bool {
        use State::*;
        matches!(
            (self, next),
            (Idle, Buffering)
                | (Buffering, Recording)
                | (Buffering, Idle)
                | (Recording, Buffering)
                | (Recording, Idle)
                | (Processing, Buffering)
                | (Processing, Idle)
                | (_, Error)
                | (Error, Idle)
        )
    }
}

/// The daemon state machine handle (kept from the scaffold; the engine drives
/// the real pipeline and this type remains the canonical transition table).
#[derive(Debug)]
pub struct Daemon {
    pub state: State,
}

impl Daemon {
    pub fn new() -> Self {
        Self { state: State::Idle }
    }

    /// Attempt a command; returns the event to emit, or None if no-op.
    pub fn handle(&mut self, cmd: &IpcCommand) -> Option<IpcEvent> {
        match cmd {
            IpcCommand::StartBuffer { .. } if self.state.can_go_to(State::Buffering) => {
                self.state = State::Buffering;
                Some(IpcEvent::BufferState {
                    recording: false,
                    seconds_buffered: 0,
                })
            }
            IpcCommand::StopBuffer if self.state != State::Idle => {
                self.state = State::Idle;
                Some(IpcEvent::BufferState {
                    recording: false,
                    seconds_buffered: 0,
                })
            }
            _ => None,
        }
    }
}

impl Default for Daemon {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_machine_allows_buffer_then_record() {
        let mut d = Daemon::new();
        let ev = d.handle(&IpcCommand::StartBuffer {
            monitor: core_types::MonitorId(0),
            mode: core_types::BufferMode::Hybrid,
        });
        assert!(matches!(ev, Some(IpcEvent::BufferState { .. })));
        assert_eq!(d.state, State::Buffering);
    }

    #[test]
    fn illegal_transition_rejected() {
        assert!(!State::Idle.can_go_to(State::Processing));
    }
}
