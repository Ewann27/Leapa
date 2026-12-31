# ARCHITECTURE.md — Leapa

## Process & threading model

```
┌──────────────────────────────────────────────────────────────┐
│ leapa-daemon (native Rust, single process, always-on)         │
│                                                               │
│  capture thread ──► GPU texture pool ──► encoder thread ──┐   │
│  (WGC/DXGI)         (owning adapter)     (MF async MFT)   │   │
│                                                            ▼   │
│  audio thread(s) ──► mixer ──► AAC ─────────────► replay-buffer│
│  (WASAPI loopback / process-loopback)              (GOP ring)  │
│                                                        │       │
│  state machine ◄── IPC dispatch ◄── src-tauri shell    ▼       │
│  tray + hotkeys (RegisterHotKey)                    clip-processor
│  overlay-win32 (Direct2D toast)                    (ffmpeg-sidecar)│
└──────────────────────────────────────────────────────────────┘
                         │ Tauri IPC (typed IpcCommand / IpcEvent)
                         ▼
              src-tauri shell ──► WebView2 editor (destroyed on close)
```

## Data flow (record path)

1. `capture-engine` acquires a frame into a pooled `ID3D11Texture2D` (zero-copy).
2. `encoder-mft` encodes on the GPU/MFT to H.264/HEVC/AV1 access units, IDR every GOP.
3. `replay-buffer` stores GOP-aligned compressed segments in a RAM/Disk/Hybrid ring.
4. On a bookmark, the ring window is sliced at GOP boundaries → an mp4/mkv.
5. `clip-processor` (ffmpeg-sidecar) does user-triggered trim/crop/compress only.

## Ring buffer math

- Segment length == GOP duration (so any slice starts on a keyframe).
- `segments_for_window(window_seconds, gop_seconds) = ceil(window / gop)`.
- Eviction removes the oldest **unpinned** segment; bookmarks pin their range.
- Hybrid: hot segments in RAM, overflow spilled to disk ring.

## IPC contracts

- Commands: `IpcCommand` (start/stop buffer, save bookmark, export clip, set hotkey).
- Events: `IpcEvent` (buffer state, clip saved, game detected, encoder fallback, error).
- Single source of truth: `crates/core-types/src/lib.rs`; mirrored in `ui/src/ipc.ts`.

## Failure policy

- Hardware encoder init fails → walk `fallback_chain()` to software; emit
  `IpcEvent::EncoderFallback`. **Never silently stop recording.**
- Audio device drop → QPC gap filler bridges the hole; soft-limiter before encode.

## Encoder note (MF Sink Writer)

- Encoding uses an MF **Sink Writer** with an H.264 output type + NV12 input type.
- **`MF_LOW_LATENCY=1` is mandatory** — without it the hardware H.264 MFT rejects the
  NV12 input type (`0xC00D36B4`) and nothing records. `MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS=1`
  makes MF prefer the hardware encoder. Verified on AMD RX 9060 XT / Win10 19045.
- Replay segments are short Sink Writer sessions (whole, independently playable MP4s).
  Slice 4 stitches GOP-aligned segments **losslessly** by demuxing their AVCC samples
  (no re-encode) and remuxing one continuous MP4 with summed sample durations.

## Known OS limitations (documented, not hidden)

- Exclusive-fullscreen games bypass DWM: overlays may not composite; WGC may capture black.
- Win10 19045: WGC yellow capture border cannot be hidden → default to DXGI.
- Some anti-cheats heuristically flag desktop duplication / overlay windows even though
  Leapa is fully out-of-process; see `docs/ANTI_CHEAT_POLICY.md`.
