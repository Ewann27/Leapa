//! Per-application WASAPI **process loopback** capture.
//!
//! `ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, ...)` with
//! `AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS` captures the audio rendered by one
//! process tree — nothing else running on the machine. `LoopbackMode`:
//!
//! - `IncludeTargetTree` — only the target process and its children (a game's
//!   whole tree, resolved with `resolve_root_pid` on the session side).
//! - `ExcludeTargetTree` — "Everything Else": every process except the target tree.
//!
//! The stream is normalized to the canonical 48 kHz stereo float32 format by
//! WASAPI (`AUTOCONVERTPCM`), and output blocks sit on a QPC timeline with
//! silence gap filling (see [`crate::timeline`]). The virtual loopback device
//! only returns packets while the target is actually rendering audio, so a
//! silent app yields silence-filled blocks rather than a stalled stream.

use core_types::AudioConfig;
use windows::Win32::Media::Audio::AUDCLNT_STREAMFLAGS_LOOPBACK;

use crate::stream::{CaptureStream, ComGuard, activate_process_loopback};
use crate::timeline::TimelineStats;
use crate::{AudioBlock, AudioError, AudioSource};

/// Which processes a process-loopback client captures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopbackMode {
    /// Capture only `target_pid` and its process tree (`INCLUDE_TARGET_PROCESS_TREE`).
    IncludeTargetTree,
    /// Capture everything *except* `target_pid` and its process tree
    /// (`EXCLUDE_TARGET_PROCESS_TREE`) — the "Everything Else" source.
    ExcludeTargetTree,
}

/// A live process-loopback capture stream (canonical 48 kHz stereo float32).
pub struct ProcessLoopback {
    stream: CaptureStream,
    /// Balances the MTA init done in `new` (must be dropped on the thread that
    /// created it; keep the reader on that thread or create it there).
    _com: ComGuard,
}

impl ProcessLoopback {
    /// Activates and starts a process-loopback client for `target_pid`.
    ///
    /// Initializes COM (MTA) on the calling thread and keeps it initialized
    /// until drop; call `read_block`/`read_block_timeout` from this thread (or
    /// initialize COM yourself on the reader thread).
    pub fn new(target_pid: u32, mode: LoopbackMode) -> Result<Self, AudioError> {
        let com = ComGuard::mta();
        let include_tree = matches!(mode, LoopbackMode::IncludeTargetTree);
        let client = unsafe { activate_process_loopback(target_pid, include_tree) }?;
        // Process loopback is a loopback capture: LOOPBACK flag is required.
        // Initialize errors surface as AudioError::Wasapi(hr).
        let stream = unsafe {
            CaptureStream::start(client, AUDCLNT_STREAMFLAGS_LOOPBACK, AudioConfig::default())
        }
        .map_err(|e| AudioError::Wasapi(e.code().0))?;
        Ok(Self { stream, _com: com })
    }

    /// Next canonical 10 ms block, blocking at most `timeout_ms` while the
    /// target has not produced any audio yet (`Ok(None)` in that case only).
    /// Once audio has been seen, silence is synthesized on the QPC grid during
    /// quiet periods, so every 10 ms slot yields a block.
    pub fn read_block_timeout(
        &mut self,
        timeout_ms: u32,
    ) -> Result<Option<AudioBlock>, AudioError> {
        self.stream.read_block_timeout(timeout_ms)
    }

    /// Timeline counters: emitted blocks, gap-filled frames, trimmed/dropped late frames.
    pub fn stats(&self) -> TimelineStats {
        self.stream.timeline().stats()
    }
}

impl AudioSource for ProcessLoopback {
    fn config(&self) -> &AudioConfig {
        self.stream.timeline().config()
    }

    /// Blocking pull of the next canonical block; waits until the target
    /// renders audio or, once started, until the next QPC slot is due.
    fn read_block(&mut self) -> Result<Option<AudioBlock>, AudioError> {
        loop {
            if let Some(block) = self.read_block_timeout(1_000)? {
                return Ok(Some(block));
            }
        }
    }
}
