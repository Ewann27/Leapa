# Audio Pipeline

Canonical internal format: **48 kHz stereo float32**, encoded to **AAC-LC**
(bitrate configurable, default 192 kbps).

## Sources

1. **Desktop loopback** — WASAPI render-device capture (system audio).
2. **Process loopback** — `ActivateAudioInterfaceAsync` with
   `AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS` to capture a specific process
   (`audio-engine::ProcessLoopback`).
   - A **root-PID resolver** walks the process tree so a game's child processes
     (launchers, audio helpers) are included.
   - `LoopbackMode::IncludeTargetTree` captures only that tree;
     `LoopbackMode::ExcludeTargetTree` captures "Everything Else" (all audio
     except the target tree).
   - The virtual loopback device is driven with `AUTOCONVERTPCM |
     SRC_DEFAULT_QUALITY` into the canonical 48 kHz stereo float32 format, so
     nothing ever calls `GetMixFormat`/`IsFormatSupported`/`GetDevicePeriod`/
     `GetCurrentPadding`/`GetBufferSize` on it (`E_NOTIMPL`).
3. **Microphone** — optional capture device (`audio-engine::MicCapture`, default
   or named endpoint, same canonical format via `AUTOCONVERTPCM`).
   - On/off toggle: off emits silence blocks on the same QPC timeline.
   - Gain 0 %–200 % (`set_gain` / `set_gain_percent`) applied in float, then
     through `soft_limit(_, 0.9)`. The Windows system mixer volume is never touched.
   - Exclusive Mode contention (`AUDCLNT_E_DEVICE_IN_USE`) is returned as
     `AudioError::MicrophoneExclusiveMode` so the UI can warn without stopping
     the other tracks.

## Rules

- The activation completion handler is an **agile MTA object**
  (`#[implement(IActivateAudioInterfaceCompletionHandler)]`, `windows-core`).
  The activation `PROPVARIANT` is a hand-built `VT_BLOB` wrapped in
  `ManuallyDrop` (see AGENTS.md CRITICAL process-loopback invariants).
- **Timeline / QPC gap filler** (`audio-engine::Timeline`): packets are sliced
  into 480-frame (10 ms) blocks stamped with the QPC time of their first frame.
  A QPC hole between packets is bridged with silence (never left to drift), a
  packet that starts behind the emitted span is trimmed/dropped, and once the
  stream has been quiet for 40 ms the missing tail of the current block is
  synthesized as silence so a real-time consumer keeps receiving blocks on the
  clock. Loopback packets during silence arrive flagged `AUDCLNT_BUFFERFLAGS_SILENT`
  and are emitted as zeros without reading the data pointer.
- **MMCSS**: audio capture threads register `"Pro Audio"` via
  `audio-engine::ProAudio::enter()`.
- **Soft-limiter** (`audio-engine::soft_limit`) before encode to prevent clipping.
- **Track mixer** combines desktop + process + mic with per-track gain/mute.

## Live probe

`cargo run -p audio-engine --example audio_probe -- --tone` renders a 440 Hz
sine in-process and captures it through process loopback (no other app needs to
play anything); `--tone --exclude 4` exercises "Everything Else",
`--tone --exclude self --expect-silence` proves the target tree is excluded,
`--mic --gain 100` probes the default microphone (gain step + on/off toggle).

## Failure handling

- Device disconnect → re-enumerate, fall back to default render device, emit
  `IpcEvent::Error`. Never kill the recording because audio dropped.

## Clock drift

- Video PTS and audio PTS both derive from QPC. The muxer aligns on a common
  QPC origin; drift is corrected by re-anchoring at each IDR.
