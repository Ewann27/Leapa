//! # app-daemon
//! Headless orchestration service. Owns the capture/audio/encode/buffer pipeline,
//! a tray icon, a storage-quota cleaner, and the top-level state machine. The
//! Tauri shell (`src-tauri/`) forwards typed `IpcCommand`s here and streams
//! `IpcEvent`s back to the UI.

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

/// The daemon holds the pipeline and a current state.
#[derive(Debug)]
pub struct Daemon {
    pub state: State,
}

impl Daemon {
    pub fn new() -> Self {
        Self { state: State::Idle }
    }

    /// Attempt a command; returns the event to emit, or None if no-op.
    /// OS-facing effects are implemented in slices; transitions are enforced now.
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

fn main() {
    // Slice: init tracing-subscriber with a rotating file sink, build the tray,
    // start the tokio runtime, and dispatch IPC commands into `Daemon::handle`.
    let mut daemon = Daemon::new();
    let _ = daemon.handle(&IpcCommand::StartBuffer {
        monitor: core_types::MonitorId(0),
        mode: core_types::BufferMode::Hybrid,
    });
    println!("leapa-daemon scaffold: state = {:?}", daemon.state);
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
