# AGENTS.md — Leapa

Operating manual for AI agents and contributors. Read before changing code.

## Build commands

```sh
cargo check                 # core engine workspace only (fast, no Tauri/WebView2)
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo deny check
cargo machete               # unused deps
# Full app (standalone shell, needs Node + WebView2):
cd src-tauri && cargo tauri dev
```

## Non-negotiable invariants (anti-cheat safety)

NEVER introduce any of the following — they are the product's core promise:

- DLL injection / `CreateRemoteThread` / patching a game process
- Hooking DirectX/Vulkan `Present` / `SwapChain` / `IDXGISwapChain`
- Kernel drivers or any `DeviceIoControl` to a filter driver
- `ReadProcessMemory` / `WriteProcessMemory` on another process
- Input synthesis (`SendInput`) or low-level hooks (`SetWindowsHookEx` with
  `WH_KEYBOARD_LL` / `WH_MOUSE_LL`)

Allowed OS surfaces:

- **Video:** Windows Graphics Capture, DXGI Desktop Duplication (`IDXGIOutputDuplication`)
- **Audio:** WASAPI render-device loopback + WASAPI **process** loopback
- **Hotkeys:** `RegisterHotKey`
- **Game detection:** `SHQueryUserNotificationState`, `GetForegroundWindow` + rect, process allowlist
- **Overlay:** raw Win32 layered topmost window + Direct2D

`deny.toml` bans `scrap`, `scap`, `win_desktop_duplication`, `ffmpeg-next`. Do not
re-enable them.

## Architecture rules

- `crates/core-types` is the ONLY place shared DTOs live. UI `ui/src/ipc.ts` mirrors it —
  keep both in sync in the same PR.
- `src-tauri` is a SEPARATE cargo workspace. Never add it to the root workspace members.
- Heavy native deps (`windows`, `windows-capture`, `wasapi`, `tauri`, `ffmpeg-sidecar`)
  are pinned in `[workspace.dependencies]` and wired **per crate per slice**.
- `ffmpeg-sidecar` runs ONLY on explicit user export/trim/crop/compress — never in the
  live capture loop.
- The Tauri editor window must be **destroyed on close** (`destroyOnClose`), never hidden.
- On Windows 10 build 19045 default to **DXGI** (WGC capture border cannot be hidden there).

## CRITICAL encoder invariant — do NOT remove

The MF Sink Writer **must** be created with the `MF_LOW_LATENCY` attribute set to 1
(see `encoder-mft::H264SinkWriter::new`). Without it, the hardware H.264 MFT (AMF/NVENC/QSV)
rejects the NV12 input media type with `0xC00D36B4` (`MF_E_INVALIDMEDIATYPE`) and **no
recording is possible**. This was verified on real AMD RX 9060 XT / Win10 19045 hardware.
`MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS` must also stay set so MF prefers the hardware
encoder. Any refactor that drops `MF_LOW_LATENCY` will silently break encoding at runtime.

## CRITICAL segment invariant — never `Finalize` an empty sink

A segment is one MF Sink Writer session. **Calling `finish()`/`Finalize()` on a session
that received zero samples fails with `0xC00D4A44`** ("no samples were processed by the
sink"). The rolling driver (`replay_cli`) therefore must only close a segment that holds
`> 0` frames and must *discard* (drop, not finalize) a freshly-reopened segment that never
received a frame — e.g. right after a GOP rotation or a save fired before the next frame.
Verified on real AMD RX 9060 XT / Win10 19045 hardware.

## CRITICAL cursor invariant — cache the DXGI pointer shape

DXGI Desktop Duplication does **not** bake the cursor into the desktop texture, and it
delivers the pointer shape (`GetFramePointerShape`) only on **mouse-move frames**, which
have `LastPresentTime == 0` (no new desktop pixels). Therefore:
- Read/cache the shape on **every** acquired frame (including `LastPresentTime == 0` ones)
  while `PointerPosition.Visible` is true; a moving-but-unchanged cursor arrives with
  `PointerShapeBufferSize == 0`, so **reuse the cached shape**.
- Keep the last cursor-free desktop (`last_desktop`) so a mouse-only frame can re-emit a
  composited frame — otherwise a cursor moving over a static desktop never appears.
- Clear the cache only when `Visible` goes false.
Verified on real AMD RX 9060 XT / Win10 19045 hardware (a COLOR 32x32 shape was observed
and composited via `SetCursorPos`; see `capture-engine/examples/cursor_probe.rs`).

## CRITICAL GPU scaler notes (`capture-engine::capture_nv12`)

Real-time scaled capture (e.g. 720p@60) MUST use the GPU `ID3D11VideoProcessor`
(`DxgiDuplication::capture_nv12`), NOT CPU `scale_bilinear` — the CPU scaler is ~80 ms/frame
on a Ryzen 5500 and caps at ~11 fps at 720p. Gotchas baked into the code:
- `IDXGIOutput::GetDesc` is feature-gated behind `Win32_Graphics_Gdi` in `windows` 0.101 —
  `capture-engine` must declare that feature or the crate won't build standalone.
- The VideoProcessor reads the desktop via a `CopyResource` into our own BGRA texture
  (`BIND_RENDER_TARGET`), then blts to an NV12 output texture at the target size, then
  `CopyResource` to a `STAGING` NV12 texture. On the mapped staging buffer the **UV plane
  starts at `RowPitch * height`** (not `width * height`); copy `width` bytes per row to
  skip pitch padding.
- The cursor is composited **in NV12 space after readback** (`composite_cursor_nv12`) so
  only the already-scaled NV12 is ever read back — never native BGRA.
Verified: `--res 720p --fps 60 --seconds 20` -> 1200 frames, 20.00 s, fps~60.0 on the AMD box.

## Codec capability + live-bitrate notes (`encoder-mft`)

- `detect_encoder_caps()` uses `MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, HARDWARE)` with an
  **output-type filter** per codec. The raw `IMFActivate` attributes do NOT expose
  `MF_MT_SUBTYPE` (reads back zero), so filtering by `MFT_REGISTER_TYPE_INFO` is the only
  reliable way to detect H.264 / HEVC / AV1. Measured on AMD RX 9060 XT: all three present.
- The MF Sink Writer accepts H.264 and HEVC NV12 input, but **rejects AV1** NV12 input with
  `0xC00D36B4` under this configuration. The CLI catches a codec-init failure and falls back
  to H.264 with a clean message — never crashes. HEVC output uses `hvc1`/`hvcC` (the stitcher
  in `mp4.rs` handles both `avc1`/`avcC` and `hvc1`/`hvcC`).
- Live bitrate is applied at **segment granularity** (each segment is a new Sink Writer
  session): a mid-run bitrate change takes effect on the next GOP. Per-frame `ICodecAPI`
  updates would require the direct-MFT path (deferred), not the Sink Writer.

## CRITICAL WASAPI / audio-engine notes (Phase 2)

- Session enumeration: `IMMDeviceEnumerator` (CoCreateInstance of CLSID
  `{BCDE0395-E52F-467C-8E3D-C4579291692E}` — NOT a `windows` const) -> `GetDefaultAudioEndpoint(eRender, eConsole)`
  -> `IMMDevice::Activate::<IAudioSessionManager2>` -> `GetSessionEnumerator()` -> `GetCount()` +
  **`GetSession(i)`** (the method is `GetSession`, NOT `GetNext`) -> cast to `IAudioSessionControl2`.
- `IMMDevice::Activate` is feature-gated behind `Win32_System_Com_StructuredStorage` +
  `Win32_System_Variant` and takes NO iid arg (derives it from the generic `T`).
- `IAudioSessionControl2::GetDisplayName` returns `Result<PWSTR>` (CoTaskMem-allocated) ->
  free with `CoTaskMemFree`; `IsSystemSoundsSession` returns `HRESULT` (S_OK == it IS a system
  sounds session), NOT a BOOL.
- Root-PID resolution (`resolve_root_pid`) walks the ToolHelp parent chain while the PARENT's
  image name matches — the top of a Chromium/Electron tree (Discord/Spotify). Unit-tested.
- `IMMNotificationClient` uses the `#[implement]` macro, which requires `windows-core` as a
  DIRECT dependency. `DeviceWatcher` inits COM (MTA) itself and balances `CoUninitialize` on
  drop (discover runs its own init/uninit pair; don't assume COM stays up).

## CRITICAL process-loopback invariants (Slice 2b, verified on AMD RX 9060 XT / Win10 19045)

- Activation: `ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&prop), &handler)`
  with `AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS { TargetProcessId, ProcessLoopbackMode = INCLUDE|EXCLUDE_TARGET_PROCESS_TREE }`.
  The handler is `#[implement(IActivateAudioInterfaceCompletionHandler)]` (agile by default in
  `windows-implement` 0.101 — the callback fires on a WASAPI worker thread); wait on a
  `(Mutex<bool>, Condvar)` with a 5 s timeout, then `IActivateAudioInterfaceAsyncOperation::GetActivateResult`.
- **The activation `PROPVARIANT` must be a hand-built `VT_BLOB`.** `InitPropVariantFromBuffer`
  produces `VT_VECTOR|VT_UI1` (0x1011), which the API rejects with `E_INVALIDARG` (0x80070057).
- **Wrap that `PROPVARIANT` in `ManuallyDrop`.** `windows` 0.101 implements `Drop for PROPVARIANT`
  as `PropVariantClear`, which `CoTaskMemFree`s `blob.pBlobData`. Our blob points at the stack
  `AUDIOCLIENT_ACTIVATION_PARAMS`, so a normal drop corrupts the heap → `STATUS_HEAP_CORRUPTION`
  (0xC0000374) right after activation. The API deep-copies the params; nothing to clear.
- `IAudioClient::Initialize` on the virtual loopback device: `AUDCLNT_SHAREMODE_SHARED`, flags
  `LOOPBACK | EVENTCALLBACK | AUTOCONVERTPCM | SRC_DEFAULT_QUALITY`, `hnsBufferDuration = 0`,
  canonical `WAVEFORMATEX` (tag 3 IEEE float, 2 ch, 48 kHz, 32-bit, cbSize 0), `None` session GUID.
  NEVER call `GetMixFormat` / `IsFormatSupported` / `GetDevicePeriod` / `GetCurrentPadding` /
  `GetBufferSize` on this client (`E_NOTIMPL`).
- Packets are 10 ms, QPC-stamped, and arrive even during silence with
  `AUDCLNT_BUFFERFLAGS_SILENT` (`data` must not be dereferenced; emit zeros). `timeline.rs`
  slices them into 480-frame blocks on a QPC grid (`GAP_EPS_US` 1.5 ms absorbs jitter,
  holes become silence, late audio is trimmed/dropped, silence blocks are synthesized after
  `SILENCE_HOLD_US` 40 ms of quiet). Measured: 10 s tone = 1000 blocks / 480000 frames /
  10.00 s QPC span / 0 gaps / 0 trims, amplitude/RMS match the source sine; EXCLUDE self with
  a tone playing in self = 200 zero blocks (200 SILENT packets).
- Mic capture (`MicCapture`) uses the same canonical format + `AUTOCONVERTPCM` on a real
  capture endpoint (default `eCapture`/`eConsole` works). `AUDCLNT_E_DEVICE_IN_USE` (0x8889000A)
  on `Initialize` maps to `AudioError::MicrophoneExclusiveMode`; gain 0.0–2.0 is applied in
  float and passed through `soft_limit(_, 0.9)`; toggling off emits zeros on the same timeline.
- `AudioSource: Send` needs `unsafe impl Send for CaptureStream` (WASAPI capture clients are
  free-threaded MTA objects; created in an MTA `ComGuard`, which balances `CoUninitialize` on drop).
- Probe CLI: `cargo run -p audio-engine --example audio_probe -- --tone` (self-contained: renders a
  440 Hz sine in-process and captures it), `--tone --exclude 4` (Everything Else),
  `--tone --exclude self --expect-silence`, `--mic --gain 100`, `--list`.

## CRITICAL multi-track AAC / MP4 invariants (Slice 2c, verified on AMD RX 9060 XT / Win10 19045)

- The MF MP4 Sink Writer takes at most one audio + one video stream per file, so every
  audio track is encoded into its own audio-only AAC-LC sidecar MP4 per GOP segment
  (`encoder-mft::AacTrackWriter`: output `MFAudioFormat_AAC`, 48 kHz stereo,
  `MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION = 0x29`, payload type 0 (raw); input
  `MFAudioFormat_Float`, 48 kHz stereo; timestamps from the cumulative sample count).
  The empty-sink `Finalize` guard applies to the AAC writers too.
- MF's in-box AAC-LC encoder accepts exactly **96 / 128 / 160 / 192 kbps** for 48 kHz
  stereo; every other value in 64..320 is rejected by `SetInputMediaType` with
  `0xC00D36B4` (measured). `nearest_supported_aac_bitrate()` maps a 64..320 request to
  the nearest supported rate; the CLI prints the effective rate.
- The sidecar MP4 MF writes has `moov` at EOF (not faststart), an 84-byte `mp4a` sample
  entry containing `esds`, no `edts`/`elst`, timescale 48000, `stts` entries of 1024,
  and emits exactly N AAC frames for N*1024 input samples (no padding / delay list).
- `replay-buffer::mp4::mux_multitrack(video, &[audio...])` writes `ftyp` -> `moov` ->
  `mdat` (faststart). `mdat` layout: all video samples first, then each audio track's
  samples contiguously; every track is ONE chunk whose `stco` points into `mdat`; audio
  sample entries (`mp4a` + `esds`) are copied VERBATIM from the sidecars; audio `tkhd`
  duration is rescaled to the movie (video) timescale; `alternate_group = 0` so every
  audio track is independently selectable; empty audio tracks are skipped.
- Ring segment = video MP4 + per-track audio sidecar bytes (same count in every
  segment, else `BufferError::TrackMismatch`); eviction, disk spill and cleanup apply to
  sidecars too. `merge_audio` concatenates sidecar samples per track and rejects a
  sidecar whose `mp4a`/`esds` entry changes between segments.
- AAC frame grid: per segment the CLI encodes audio up to
  `round(video_frames_total * 48000 / (fps * 1024))` AAC frames (1024 samples each).
  `audio_fed[k]` is the CUMULATIVE samples already encoded for track k — never compare a
  fresh per-segment writer's frame count against the cumulative target (that re-encodes
  all prior audio every segment). Deficit is zero-padded, surplus stays pending for the
  next segment; a zero-need segment gets one 1024-sample frame so no AAC sink is ever
  finalized empty.
- `windows` 0.101 `IMFSourceReader` needs a FRESH reader per audio stream: after one
  stream hits ENDOFSTREAM, a reused reader returns ENDOFSTREAM for the other streams
  without decoding them.
- Live verification (`D:\leapa-test`): 12 s @30fps, 6 GOP segments -> 1 video trak
  (1920x1080, 360 frames, 12.000 s) + 3 `mp4a` traks (563 frames each = 12.011 s),
  faststart, and MF Source Reader decodes the 440 Hz tone / 660 Hz tone / mic as
  separate streams.

## Slice workflow

Each feature is a compiling, tested vertical slice:
1. Add the crate's real deps (uncomment in its Cargo.toml).
2. Implement the FFI/logic behind the existing trait/type.
3. Add unit tests; keep `cargo check`/`test`/`clippy` green.
4. Do not leave `NotImplemented` errors in a merged slice.
