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

## Multi-track AAC-LC MP4 (Slice 2c)

Every recording is one MP4 with a video track plus **N separate AAC-LC audio
tracks** (48 kHz stereo, one per audio source):

| MP4 track | Content |
|-----------|---------|
| 1 | Video (H.264 / HEVC) |
| 2 | Audio track 0 — active game / app (`INCLUDE_TARGET_PROCESS_TREE` on a root PID), or the first active session when no game is detected |
| 3..N+1 | Further discovered / selected apps (`INCLUDE`, one root PID each) |
| optional | "Everything Else" (`EXCLUDE_TARGET_PROCESS_TREE` on the game's tree) — only when explicitly requested, as an alternative to per-app tracks so nothing is captured twice |
| last | Microphone (gain 0–200 %, soft limiter, mute toggle) |

How it is produced:

- Each GOP segment is encoded exactly like before for video (`H264SinkWriter`),
  and every audio track gets its own audio-only AAC-LC **sidecar MP4** for that
  segment (`encoder-mft::AacTrackWriter`, MF Sink Writer, `mp4a` + `esds`).
- The ring stores the video segment + its audio sidecars together (eviction,
  RAM/Disk/Hybrid placement and bookmarks cover all of them).
- Export stitches video and every audio track **losslessly** (no re-encode):
  `replay-buffer::mp4::mux_multitrack` concatenates each track's samples in
  segment order into one faststart MP4 (`moov` before `mdat`), video first,
  track ids 1..N+1.
- Audio frames sit on a grid locked to the video: after `F` video frames the
  audio tracks hold `round(F * 48000 / (fps * 1024))` AAC frames (1024 samples
  each), so the audio duration matches the video duration within half an AAC
  frame and never drifts across segments. Missing samples are zero-filled;
  surplus stays buffered for the next segment.
- Bitrate: the CLI accepts `--audio-bitrate 64..320` kbps per track; the in-box
  MF AAC-LC encoder only accepts **96 / 128 / 160 / 192 kbps** for 48 kHz stereo
  (other values fail with `0xC00D36B4`), so the request is mapped to the nearest
  supported rate and the effective rate is printed.

### CLI (`replay_cli`)

```text
--audio auto|off          auto-discover active sessions as INCLUDE tracks (default off)
--audio-pid <p[,p..]>     explicit INCLUDE root PIDs, in final audio-track order
--audio-exclude <pid>     add an "Everything Else" EXCLUDE track (all audio except that tree)
--mic on|off              add the microphone as the LAST audio track (default off)
--mic-gain <pct>          microphone gain 0..200 % (default 100)
--audio-bitrate <kbps>    AAC-LC bitrate per track 64..320 (default 192)
```

Example (two apps + mic):

```text
replay_cli --seconds 12 --fps 30 --bitrate 8000 --gop 2 --mode ram --out D:\leapa-test \
  --audio-pid <pidA>,<pidB> --mic on --mic-gain 100 --audio-bitrate 192
```

### Verifying the tracks

- `cargo run -p replay-buffer --example inspect_multitrack -- <file.mp4>` prints
  the faststart layout, the video track, and every `mp4a` track (sample count,
  duration, `esds` present).
- `cargo run -p encoder-mft --example decode_tracks -- <file.mp4>` decodes each
  audio stream through the MF Source Reader and prints RMS / peak / zero-crossing
  frequency per stream (distinct tones/levels prove the tracks are isolated).
- VLC: open the file, menu **Audio → Audio Track** lists "Track 1", "Track 2",
  ... in MP4 audio-track order (here audio track 0 = Track 1, etc.); pick one —
  only that track is audible. `Media Information → Codec Details` shows one
  stream per track (AAC, 48000 Hz, stereo).

## Failure handling

- Device disconnect → re-enumerate, fall back to default render device, emit
  `IpcEvent::Error`. Never kill the recording because audio dropped.

## Clock drift

- Video PTS and audio PTS both derive from QPC. The muxer aligns on a common
  QPC origin; drift is corrected by re-anchoring at each IDR.
