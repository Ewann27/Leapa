# Audio Pipeline

Canonical internal format: **48 kHz stereo float32**, encoded to **AAC-LC**
(bitrate configurable, default 192 kbps).

## Sources

1. **Desktop loopback** — WASAPI render-device capture (system audio).
2. **Process loopback** — `ActivateAudioInterfaceAsync` with
   `AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS` to capture a specific process.
   - A **root-PID resolver** walks the process tree so a game's child processes
     (launchers, audio helpers) are included.
3. **Microphone** — optional capture device.

## Rules

- The activation completion handler is an **agile MTA object** (`windows-core`).
- **QPC gap filler:** when a loopback packet is late, bridge the hole with silence
  aligned to the QueryPerformanceCounter clock so A/V stays in sync.
- **Soft-limiter** (`audio-engine::soft_limit`) before encode to prevent clipping.
- **Track mixer** combines desktop + process + mic with per-track gain/mute.

## Failure handling

- Device disconnect → re-enumerate, fall back to default render device, emit
  `IpcEvent::Error`. Never kill the recording because audio dropped.

## Clock drift

- Video PTS and audio PTS both derive from QPC. The muxer aligns on a common
  QPC origin; drift is corrected by re-anchoring at each IDR.
