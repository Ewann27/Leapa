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
# Full app (standalone shell, needs Node + WebView2; cargo-tauri CLI not installed):
cd ui && npm install && npm run build      # npm cache on D: (`npm config set cache D:\npm-cache`)
cd ../src-tauri && cargo build             # CARGO_HOME=D:\cargo; target stays in src-tauri\target
# Icons for src-tauri/icons come from the brand renderer:
cargo run -p overlay-win32 --example brand_icons -- src-tauri/icons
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
- The Tauri editor window must be **destroyed on close**, never hidden. (Tauri v2 has no
  `destroyOnClose` config key — closing destroys the window by default, and
  `src-tauri/src/lib.rs` exits the shell on `WindowEvent::Destroyed`.)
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

## CRITICAL overlay-win32 / HUD invariants (Slice 3a, verified on AMD RX 9060 XT / Win10 19045)

- Layered surfaces are plain Win32 popups: `WS_POPUP` + `WS_EX_TOPMOST | WS_EX_LAYERED |
  WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP`,
  rendered with Direct2D (`ID2D1DCRenderTarget` bound to a memory DC holding a 32bpp
  top-down DIB, `B8G8R8A8_UNORM` + `D2D1_ALPHA_MODE_PREMULTIPLIED`, DirectWrite text with
  `D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE`) and pushed with
  `UpdateLayeredWindow(..., ULW_ALPHA)` + `BLENDFUNCTION{AC_SRC_OVER, AC_SRC_ALPHA}`.
  Zero WebView2. `WDA_EXCLUDEFROMCAPTURE` is NEVER set.
- CRITICAL: `WS_EX_NOREDIRECTIONBITMAP` is `0x0020_0000` (the scaffold's
  `0x2000_0000` made `CreateWindowExW` fail with E_INVALIDARG / 0x80070057).
- `windows` 0.101 `ID2D1RenderTarget` methods are infallible (`BeginDraw`, `Clear`,
  `SetTransform`, `FillRectangle`, `FillRoundedRectangle`, `DrawRoundedRectangle`,
  `FillEllipse`, `DrawGeometry`, `DrawTextLayout` return `()`); only `EndDraw` returns
  `Result`. Do not wrap them in `map_err`. `D2D1_ALPHA_MODE_PREMULTIPLIED`,
  `D2D1_FIGURE_BEGIN_HOLLOW`, `D2D1_FIGURE_END_OPEN` live in `Direct2D::Common`;
  `D2D1_ROUNDED_RECT` / `D2D1_ELLIPSE` / `D2D1_STROKE_STYLE_PROPERTIES` in `Direct2D`.
  `BOOL` is `windows::core::BOOL`. `DefWindowProcW` is a Rust fn, so the `WNDCLASSEXW`
  `lpfnWndProc` needs a tiny `unsafe extern "system" fn` wrapper.
- Brand (assets/brand/System + Product + Themes, mirrored in `theme.rs`): Obsidian Violet
  #09090B / #111114 / #18181D / #F4F4F5 / #A1A1AA / #8B5CF6 (+ #7C3AED, #10B981, #F59E0B,
  #EF4444). Leapa mark in 64-space: arc `M50 42C50 8 14 8 14 40`, arrow
  `M5 33L14 42L23 33`, dot (50,53) r5.5, stroke 9 round caps/joins. Hero pill = 32 px
  tile r7 + 23 px mark, padding 8/20, gap 12, 15 px Inter medium text on a #18181D pill
  with radius = half height. Compact = 24 px tile r6, 18 px mark, padding 6/14, gap 8,
  13 px text. Voice: short, calm, factual ("Clip saved · 00:30", "Bookmark added",
  "Mic muted", "Mic on", "Encoder warning/recovery · detail").
- Hero toast: one-shot confirmation pulse (violet ring expand+fade, tile 0.90 -> 1.0 over
  320 ms) + 110 ms fade in / 380 ms fade out; auto-hide after
  `ToastKind::default_duration_ms` unless overridden. Positioning is pure (`layout.rs`):
  8 anchors per monitor with 24 px margin, `Free` clamped to the virtual screen;
  `ToastPlacement { anchor, x, y, monitor }` serde JSON (missing fields default to
  top-right / monitor 0).
- Position picker: same layered window resized to the virtual screen; strips
  `WS_EX_TRANSPARENT` only while `run()` is active (`PICKER_ACTIVE_EX_STYLES` keeps
  NOACTIVATE | TOOLWINDOW | TOPMOST | LAYERED | NOREDIRECTIONBITMAP) and restores
  `OVERLAY_EX_STYLES` + hides immediately on confirm/cancel. Input is polled with
  `GetCursorPos` + `GetAsyncKeyState` (no activation, no capture, no SendInput): LMB drag
  snaps to the nearest corner/edge anchor within 28 px, LMB release confirms, Enter
  confirms, Esc / right-click cancels.
- Verified on hardware (real pixels via DXGI capture of the live toast): tile #8B5CF6,
  pill #18181D, white glyph pixels exactly at the arc top (1729,41), arrow (1723,46) and
  dot (1735,54) for the top-right toast rect (1706,24,190x48); picker scrim #0F0F10 over
  a #141414 desktop, violet monitor outline, hint bar and readout box. External input
  harness: Esc -> `confirmed=false` + click-through restored; drag top-right -> bottom-left
  -> snapped `Bottom left (24,1008)` saved to `D:\leapa-test\toast-placement.json`.
- Probe: `cargo run -p overlay-win32 --example toast_probe -- --config D:\leapa-test\toast-placement.json`
  (demo + click-through diagnostics), `--pick` (drag or Esc), `--hold <ms>` (keep the hero
  toast up for a screen-capture check).

## CRITICAL quick-settings panel invariants (Slice 3b, verified on AMD RX 9060 XT / Win10 19045)

- `QuickPanel` (`overlay-win32::panel` + pure `panel_model`): Direct2D layered panel
  (336×412 logical px, DPI-scaled) at the top-right of the chosen monitor; surface
  #111114 radius 16, hairline #27272A border, display face "Leapa" (Sora when installed),
  Inter body, footer "Works in Borderless Windowed.".
- Real font detection uses `IDWriteFactory::GetSystemFontCollection` +
  `IDWriteFontCollection::FindFamilyName`: `CreateTextFormat` alone succeeds for missing
  families. Neither Inter nor Sora is installed on the dev box, so both resolve to the
  `Segoe UI` fallback (probe prints `ui=Segoe UI display=Segoe UI`).
- Controls emit typed `PanelCommand`s: `SetReplayEnabled`, `SetDesktopCapture`,
  `SetGameCapture`, `SetMicMuted(true = muted)`, `SetReplayDuration(ReplayDuration)` (10s /
  30s / 60s / 2m / 5m / 10m), `SetBufferMode(core_types::BufferMode)` (RAM / Disk /
  Hybrid), `CloseRequested`. Pure `apply_control` flips the panel's local state
  optimistically and returns `None` for no-op clicks (re-selecting the current value).
  Hit-testing is pure: `PanelLayout::control_at` from `panel_layout(scale)`.
- CRITICAL render order: `surface.resize(w, h)` MUST run before `renderer.begin_frame(dc)`.
  Binding D2D to a memory DC that has no DIB yet pushes an all-transparent layered
  surface — invisible AND click-through for `WindowFromPoint` (layered windows hit-test by
  pixel alpha) even though `WS_EX_TRANSPARENT` is cleared. Observed and fixed.
- Interaction: `open()` / `toggle()` strip `WS_EX_TRANSPARENT`
  (`PANEL_ACTIVE_EX_STYLES` = topmost | layered | noactivate | toolwindow |
  noredirectionbitmap), render once, then `place_topmost`. `poll()` is non-blocking and
  reads `GetCursorPos` + `GetAsyncKeyState` (LMB, Esc): it does NOT pump messages (the
  caller keeps `WM_HOTKEY`) and repaints ONLY on hover / press / click / state change.
  Hidden `poll()` returns immediately. Measured on hardware: 0 ms CPU over 2 s while
  hidden, while open and idle, and after dismissal. Esc / close × / outside click /
  hotkey toggle all dismiss cleanly, emit `CloseRequested` (external hotkey close
  excepted), and immediately restore `OVERLAY_EX_STYLES` + hide. Button/Esc edge state
  is snapshotted in `open()` so a held key cannot click or dismiss on open.
- Probe: `cargo run -p overlay-win32 --example panel_probe [--open-now] [--hotkey combo]`
  (registers `ctrl+alt+q` via `os-win`, blocks in `GetMessageW` while hidden). Verified:
  every control click emitted the right command and updated state; real pixels showed
  selected segments #8B5CF6 vs track #18181D, ON switch track #8B5CF6 vs OFF track
  #27272A with knob #A1A1AA; Esc, ×, outside click and hotkey toggle each restored
  click-through (`click_through_at_center=true`).

## CRITICAL headless daemon invariants (Slice 3c, verified on AMD RX 9060 XT / Win10 19045)

- `app-daemon` is now a lib (`app_daemon`) + bins `leapa-daemon` (engine), `replay_cli`,
  `ipc_cli`. Modules: `config` (`config.json`, serde defaults + `sanitized()` clamps,
  `quota_bytes()`, `resolve_dir`), `quota` (pure `plan_eviction` + `enforce_quota`),
  `chime` (in-memory PCM WAV + `PlaySoundW(SND_MEMORY|SND_ASYNC)`), `ipc`, `tray`,
  `engine`, plus the original `State`/`Daemon` state machine.
- Quota cleaner: oldest **unpinned** clips first by `modified_ms` (ties by id). Pinned /
  bookmarked (`Config::pinned_clips`, ids = file names) are never deleted; if pinned clips
  alone exceed the quota it stops and reports `over_quota` honestly. Only `*.mp4` in the
  clips folder is considered.
- Tray: icon = `overlay_win32::render_brand_icon_rgba(32)` (brand tile #8B5CF6 + white
  mark, straight RGBA; DIB is premultiplied BGRA and is un-premultiplied before
  returning). `CreateIconIndirect` takes a 32-bpp BGRA DIB + 1-bpp mask; register with
  `Shell_NotifyIconW(NIM_ADD)` on a message-only (`HWND_MESSAGE`) window; right-click
  menu via `CreatePopupMenu`/`AppendMenuW`/`TrackPopupMenuEx(TPM_RIGHTBUTTON |
  TPM_RETURNCMD)` (flags are `u32`), `SetForegroundWindow` + `PostMessageW(WM_NULL)`
  around it. Menu: Open App · Save Clip · Drop Bookmark · Toggle Replay · Toggle Mic ·
  Open Clips Folder · Quit. Verified on screen: the 16×16 violet tile appeared in the
  Windows 10 tray **overflow flyout** (191 violet pixels at 1715..1730 × 1012..1027).
- IPC: named pipe `\\.\pipe\leapa-daemon`, newline-delimited JSON. Client → daemon:
  `core_types::IpcCommand` (added SaveClip, SetReplayEnabled/DesktopCapture/GameCapture/
  MicMuted/ReplayDuration/BufferMode; mirrored in `ui/src/ipc.ts`). Daemon → client:
  `core_types::IpcEvent` (added `Stats(DaemonStats)` and `Snapshot(Box<DaemonSnapshot>)`;
  mirrored). First line after attach is `Snapshot` (stats + clips + settings).
  `windows` 0.101: `ReadFile`/`WriteFile`/`ConnectNamedPipe` need feature
  `Win32_System_IO`; `CreateNamedPipeW` returns `HANDLE` directly (check `is_invalid()`),
  `ConnectNamedPipe` "already connected" is `ERROR_PIPE_CONNECTED`. Parse errors reply
  with `IpcEvent::Error{code:"ipc_parse"}` and keep the connection open.
- Engine invariants: absolute `next_frame_at` frame schedule (never
  `last_frame + frame_dur` — that adds processing time to every frame and drops to
  ~17 fps); empty-segment Finalize guard for video AND AAC writers; cumulative
  `audio_fed[k]`; audio tracks = discovered app sessions (INCLUDE root PIDs) + mic always
  (muted via an `AtomicBool` that swaps blocks for zeros so the track timeline stays
  intact); `--run-seconds` for tests; `webview2_children_of_self()` must stay 0.
- Bookmark (`Drop Bookmark` / Ctrl+Alt+B) pins the whole buffered window in the ring.
  Because a pinned head blocks ring eviction, the daemon releases pins after the next
  Save Clip (export) or when the ring passes 2× its byte budget — `ReplayRing::unpin_all`
  (new, additive). Without that, a bookmark would grow memory forever.
- Mic toggle: `Config::mic_on == true` means UNMUTED; toggling uses
  `new_muted = cfg.mic_on` (do not invert twice — the first version logged the wrong
  state). Panel mic clicks mute/unmute without an extra toast; hotkey/tray/IPC mic
  toggles show "Mic muted"/"Mic on" toasts.
- Live verification (D:\leapa-test\daemon): IPC `Snapshot` + `Stats` stream +
  `SaveClip` → `ClipSaved`; quota deleted the oldest unpinned clips and kept
  `old_pinned.mp4`; Ctrl+Alt+B pinned 6 segments and Ctrl+Alt+S exported 14.00 s,
  releasing the bookmark; Ctrl+Alt+M muted/unmuted; Ctrl+Alt+Q opened the panel and
  clicks changed replay/mic/duration(120 s)/buffer(Disk), persisted to config.json;
  Ctrl+Alt+R paused replay; every stats line showed `webview2_children=0`.

## CRITICAL Tauri shell / UI invariants (Slice 4a, verified on AMD RX 9060 XT / Win10 19045)

- `src-tauri` (`leapa-shell`, own workspace) is the desktop UI shell: only `tauri` (feature
  **`custom-protocol`**, required so `ui/dist` is embedded and the window does not load the
  Vite dev URL), `serde`, `serde_json`, `core-types`, `app-daemon`, `windows` (101;
  `Win32_System_Pipes`/`Win32_System_IO`). No Tauri tray icon: `leapa-daemon` owns the
  single tray; no global-shortcut/store/window-state plugins (daemon owns hotkeys/config).
- `src-tauri/src/bridge.rs` keeps one persistent client connection to
  `\\.\pipe\leapa-daemon`, caches `Snapshot`/`Stats`/`ClipSaved` into `DaemonState`, and
  forwards every `IpcEvent` to the webview on Tauri event `leapa://event`. Commands:
  `daemon_state` (polled every 1.5 s for link state) and `dispatch(cmd: IpcCommand)`.
  Reconnects every 700 ms while the daemon is offline.
- **Windows pipe gotcha (cost an hour):** on the client handle, a blocking synchronous
  `ReadFile` left pending on a thread serializes `WriteFile` on the *same file object*, so
  `dispatch` deadlocked. The reader must poll `PeekNamedPipe` and call `ReadFile` only
  when `avail > 0` (15 ms poll). Also do NOT call `File::flush()` on the pipe after a
  write — it maps to `FlushFileBuffers`, which blocks until the daemon drains the pipe;
  `WriteFile` alone already queues the line. The server side (`app_daemon::ipc`) is
  unchanged and stays single-threaded non-blocking (`PeekNamedPipe` + 25 ms poll).
- Destroy-on-close verified live: 1 `msedgewebview2.exe` child while the window is open,
  `WM_CLOSE` → shell process exits and 0 WebView2 children remain. Tauri 2 only accepts a
  RELATIVE window `dataDirectory` (resolved under local app data; absolute paths are
  ignored with a warning), so the WebView2 profile lands in
  `%LOCALAPPDATA%\app.leapa.desktop\EBWebView` (~6 MB — small, fine on C:; never put npm
  cache or Cargo artifacts there). CSP: `default-src 'self'; style-src 'self'
  'unsafe-inline'; font-src 'self' data:; img-src 'self' data: blob:`.
- `tauri.conf.json` window: label `main`, 1200×800 (min 980×640), visible, centered,
  `backgroundColor` `#09090B`. Icons in `src-tauri/icons/` are generated from the brand
  renderer (`brand_icons` example: 32/128/256 PNG + ICO with PNG entries); bundle icon list
  is `32x32.png`, `128x128.png`, `icon.ico`.
- UI (`ui/`, React 19 + TS + Tailwind + Vite): fonts `@fontsource/inter` (400/500/600) and
  `@fontsource/sora` (600) imported in `main.tsx`; `lucide-react` icons (stroke 1.8).
  Tailwind colors map to CSS variables in `src/styles.css`; all four brand themes are
  defined there as `[data-theme="…"]` blocks (`lib/theme.ts` lists ids + swatches,
  `applyTheme()` sets `document.documentElement.dataset.theme`; default `obsidian-violet`).
  Voice is calm and factual ("Clip saved · 00:12", "Bookmark added", "Daemon offline").
- Shell layout: 240 px sidebar (`bg-surface`) with violet brand tile (#8B5CF6 + white mark
  SVG viewBox 0 0 64 64: arc `M50 42C50 8 14 8 14 40`, arrow `M5 33L14 42L23 33`, dot
  (50,53) r5.5), nav Home active / Settings · Library · Editor as "Soon", bottom link
  status dot (`bg-success` connected / `bg-warning` offline) + pipe label. Home view
  (`views/HomeView.tsx`): 48 px header row (main has `pt-7` = 28 px top padding) with
  Bookmark (w-132) and Save clip (w-128, primary) buttons right-aligned → Save clip center
  sits at client (W−96, 52) (used by the live click probe); buffer card with bar; metric
  cards (GPU encoder + hardware/software dot, FPS, active audio tracks chips,
  WebView2 children); recent clips list; pending states (spinner + "Saving…" cleared by
  `ClipSaved` or 8 s fallback); toast bottom-right (`toast-in`, 180 ms ease-out, auto-hide
  2.8 s); offline callout card. Buttons use `.btn` press scale 0.97 and `--ease-out` motion
  tokens; reduced-motion honored.
- `DaemonStats` gained `audio_tracks: Vec<String>` (labels of spawned tracks, e.g.
  `MICROPHONE gain 100%`) — mirrored in `ui/src/ipc.ts`. TS `IpcCommand` unit variants are
  bare strings (`"SaveClip"`, `"StopBuffer"`); data variants are `{ Variant: { … } }`.
- Live verification (D:\leapa-test\ui4a-probe.ps1, shots in `overlay-shot\ui4a_*.png`):
  window class `Tauri Window`; pixel scan of the 1200×800 client shows amber present and
  emerald≈0 while offline, amber 0 / emerald 156 after `leapa-daemon` starts; a real mouse
  click on Save clip saved `leapa_replay_*.mp4` (8.33 s, 5 segments, 2 audio tracks) and
  raised the toast (toast-region emerald pixels > 0). Debug builds must be foreground
  (topmost) for DXGI captures — another window on top yields a static wrong frame.
  `src-tauri` unit test `bridge_connects_caches_snapshot_and_dispatches_commands` covers
  snapshot cache, command round-trip and `ClipSaved` merge over a test pipe.
- `cargo fmt --all --check` and `cargo clippy --all-targets -- -D warnings` must also stay
  green inside `src-tauri` (run there separately).

## CRITICAL Settings dashboard invariants (Slice 4b, verified on AMD RX 9060 XT / Win10 19045)

- IPC surface (mirrored in `ui/src/ipc.ts`): new `IpcCommand`s `SetMonitor`, `SetResolution
  {width,height}` (0 = native), `SetFps`, `SetBitrate`, `SetCodec`, `SetCaptureCursor`,
  `SetRamCap`, `SetQuotaGb`, `PickFolder{kind}`, `SetMicGain`, `SetOutputDevice`,
  `SetAudioBitrate`, `SetIncludeOtherApps`, `SetChimeOnSave`, `ListAudioSessions`,
  `ListOutputDevices`, `PickToastPosition`, `SetTheme`. New `IpcEvent`s `AudioSessions`,
  `OutputDevices`, `FolderPicked{kind,path}`, `ToastPlacementPicked{confirmed,anchor}`.
  `DaemonSnapshot` gained `hotkey_status: Vec<HotkeyStatus>` (bridge + UI mirror too).
- New `Config` fields (serde defaults keep old config files valid): `capture_cursor`,
  `output_device_id`, `include_other_apps`. `sanitized()` snaps `audio_bitrate_kbps`
  strictly to 96/128/160/192 (`snap_aac_bitrate`, ties go up), lowercases/validates
  `theme_id` against `THEME_IDS`. **Config enum strings are kebab/lower case**
  (`toast_placement.anchor` = `"top-right"` / `"free"`, NOT `"TopRight"`);
  a wrong enum string makes `Config::load` silently fall back to defaults and the daemon
  immediately overwrites the file — keep test configs matching snapshot JSON.
- **Restart-only settings must never be read live.** `Runtime` now snapshots the startup
  pipeline parameters: `enc_cfg.fps` (not `self.cfg.fps`) for `flush_segment_audio`, and
  `out_res: Option<Resolution>` (not `self.cfg.resolution`) for `capture_nv12`. Changing
  `cfg.fps`/`resolution`/`bitrate`/`codec`/`monitor`/`ram_cap`/`include_other_apps`/
  `output_device_id`/`temp_dir` only persists for the next start; reading them live once
  corrupted the AAC frame target and stalled capture with
  `Finalize(audio) 0xC00D4A44`. UI pills: live = duration/desktop/game toggles/cursor/
  quota/mic toggle+gain/chime/hotkeys/toast position/theme/clips folder; next segment =
  buffer mode/audio bitrate; next restart = monitor/resolution/fps/bitrate/codec/ram cap/
  temp folder/include other apps/output device.
- Live mechanisms: `SetReplayDuration`/`SetBufferMode`/`SetQuotaGb` (`run_quota()` runs
  immediately)/`SetCaptureCursor` (`dup.set_capture_cursor`) apply instantly; mic gain is a
  shared `Arc<AtomicU32>` (f32 bits) applied per block in the mic track thread with
  `audio_engine::apply_gain` (mic opens at 100%, so gain is live and mute still zeroes
  first); the chime WAV is always synthesized and the play site checks `cfg.chime_on_save`
  (live); `SetAudioBitrate` snaps and updates `self.eff_audio_kbps` → next segment;
  `SetCodec` rejects unsupported codecs with `Error{code:"codec_unsupported"}` (H.264 always
  allowed, HEVC needs `caps.hevc`, AV1 needs `caps.av1` and the UI shows the honest
  fallback note: MF rejects AV1 NV12 input, engine falls back to H.264 at start).
  `src-tauri` exposes `encoder_caps` (depends on `encoder-mft`) for the codec selector.
- Every config-mutating IPC arm calls `persist_cfg()` then `notify_changed()`
  (`refresh_snapshot()` + push `IpcEvent::Snapshot`) so the UI updates immediately.
  `refresh_snapshot()` injects `settings.monitors = [{index,label}]` (e.g.
  `Display 1 · 1920×1080 @ 240 Hz`) — not persisted.
- Hotkeys: `register_hotkeys` returns `Vec<HotkeyStatus>` (`ok=false` + calm detail for
  empty / duplicate of another Leapa hotkey / `already taken by another app` via
  `os_win::HotkeyError::Conflict`); `SetHotkey` lowercases, persists, then
  `reload_hotkeys()` (unregister → register → notify). UI captures combos in
  `HotkeyButton` (Ctrl/Alt/Shift + letter/digit/F1–F12/space; Win key ignored; Esc
  cancels) and shows `hotkey_status` warnings inline.
- Background modal UI never blocks the capture loop: `folders/picker` run on worker
  threads and post `BgMsg::{Folder,Toast}` through `bg_tx/bg_rx`, drained in the main loop
  next to `cmd_rx`. `PickFolder` → `devices::pick_folder` (IFileOpenDialog, FOS_PICKFOLDERS,
  STA on the worker). `PickToastPosition` → `PositionPicker::run(&placement,
  &ToastKind::clip_saved(30))` on the worker; confirmed updates `cfg.toast_placement`
  (anchor can become `"free"` with x/y), cancel/Esc emits `confirmed:false` and leaves the
  config untouched. Clips-folder choice updates `self.clips_dir` + runs the quota cleaner
  live; temp-folder choice is next-restart.
- `crates/app-daemon/src/devices.rs`: `list_output_devices()` (IMMDeviceEnumerator
  `EnumAudioEndpoints(eRender, ACTIVE)`, `PKEY_Device_FriendlyName` must be hand-built
  `PROPERTYKEY {fmtid a45c254e-…, pid 14}` because windows 0.101 exposes no const;
  CLSID `bcde0395-…` also hand-built; PROPVARIANT string via `bstrVal.display()` /
  `pwszVal.to_string()`; default endpoint flagged and sorted first). `IpcCommand` arm
  `ListAudioSessions` maps `audio_engine::discover_audio_sessions()` to `AudioSessionInfo`.
  Needs windows features `Win32_System_Com`, `Win32_UI_Shell_PropertiesSystem`.
- **Named-pipe server is single-client**: `app_daemon::ipc` serves one connection at a time,
  so while the Tauri shell is attached a second `ipc_cli` cannot connect (it exits with
  "could not connect"). Close the UI before driving the daemon from `ipc_cli` in probes.
  `ipc_cli --send` from PowerShell 5.1 must escape double quotes (`'{\"SetFps\":{\"fps\":60}}'`).
- UI (`ui/`): new `components/Controls.tsx` (Card, Row+Pill, Toggle, Segmented, Slider,
  NumberField, Dropdown, HotkeyButton) and `views/SettingsView.tsx` with five tabs
  (Capture & Quality, Storage & Buffer, Audio, Hotkeys & Overlay, Themes & Appearance).
  Slider thumb `transform: scale(1.12)` on `:active`, accent fill via `--pct`; buttons
  press `scale(0.97)`; dropdown 180 ms ease-out in / 144 ms out scaling from top-right with
  30 ms list stagger; all colors from theme CSS variables. Sidebar Settings is now
  navigable; `App.tsx` applies `settings.theme_id` on attach/change and Settings theme
  cards call `applyTheme` optimistically before `SetTheme`. Bitrate estimates:
  RAM ≈ `(bitrate + audio_kbps×tracks) × duration / 8 / 1024` MB, SSD ≈
  `kbps/8 × 3600 × 2 h × 365 / 1024²` TBW/yr.
- Live verification (`D:\leapa-test\ui4b-probe.ps1`, shots `overlay-shot\ui4b_*.png`):
  IPC batch persisted duration 45/fps 60/bitrate 20 Mbps/res 1920×1080/cursor off/ram cap
  512 MB/quota 3.5 GB/gain 150%/AAC 150→160/chime on/hotkeys incl. duplicate conflict
  (`DropBookmark ok:false`) + AudioSessions/OutputDevices events (Realtek default + AMD
  HDMI output) with 0 daemon errors; picker drag confirmed → `anchor:"free" x:665 y:316`,
  Esc → `confirmed:false` unchanged; folder dialog (class `#32770`) WM_CLOSE →
  `FolderPicked{Temp,path:null}`; persisted graphite-amber loaded on attach
  (canvas px 17,17,17); keyboard-driven Settings → Themes → Midnight Slate wrote
  `theme_id=midnight-slate` and canvas px became 11,17,32; destroy-on-close 1→0; relaunch
  in minimal-daylight rendered canvas 250,250,250; restored obsidian-violet.

## CRITICAL Clip Library / Editor invariants (Slice 4c, verified on AMD RX 9060 XT / Win10 19045)

- New IPC (mirrored in `ui/src/ipc.ts`): commands `ListClips`, `PinClip{clip_id,pinned}`,
  `DeleteClip{clip_id}`, `OpenClipFolder{clip_id: Option}`, `GetClipTracks{clip_id}`, and
  `ExportClip{clip_id, trim: Option<TrimRange{start_us,end_us}>, crop: Option<CropRect{x,y,width,height}>,
  audio: Vec<AudioTrackMix{index,muted,solo,gain_pct}>, target: ExportTarget}`.
  Events: `Clips(Vec<ClipSummary>)`, `ClipTracks{clip_id,duration_us,width,height,tracks}`,
  `ClipDeleted{clip_id}`, `ExportPlanned{clip_id,target_label,video_kbps,note}`. Types
  `TrimRange`, `CropRect`, `AudioTrackMix`, `ExportTarget` (`Discord20|TenMb|FiftyMb|
  HundredMb|Original|SmartTrim|Custom{mb}`), `ClipAudioTrack{index,codec,sample_rate,
  channels,duration_ms,bytes}`. `ClipSummary` gained `bookmarked`, `duration_us`,
  `created_unix_ms`, `width`, `height`, `audio_tracks` (all `#[serde(default)]`).
- Clip ids are bare `.mp4` file names: `valid_clip_id` rejects empty, non-`.mp4`, `/`, `\`,
  `:`, `..` (`Error{code:"clip_invalid"}`); missing file → `clip_not_found`. Never join an
  unvalidated client id onto `clips_dir`.
- `Config.bookmarked_clips: Vec<String>` (deduped independently of `pinned_clips`): a clip
  saved while a bookmark was pending (`self.bookmarked`) is recorded there → Library
  "Bookmarked" filter; `DeleteClip` removes ids from both lists + `clip_cache`.
- `refresh_snapshot()` enriches clips through `probe_clip(bytes)` (`replay_buffer::mp4::
  demux` + `demux_audio_tracks`), cached in `Runtime.clip_cache: HashMap<id,
  (modified_ms, ClipMetaLite)>` so unchanged files are not re-parsed every second. mp4a
  box layout: 8-byte box header + AudioSampleEntry v0 → **channelcount at entry[24..26],
  samplerate (16.16) at entry[32..36]** (offsets 18/26 were wrong → 0); fallback channels
  2 / timescale. Verified on real clip: `1920x1080 8.33s 2 audio track(s)`, 48 kHz stereo.
- Export planning lives in `Runtime::handle_export` (Phase 5 executes it): validates trim
  (`end > start >= 0`) and crop (inside frame when size known → else `export_invalid`),
  computes active audio tracks (muted unless soloed when any solo is set; gain 0 = silent)
  × `eff_audio_kbps`, target MiB (`Discord20` → **19.0 MiB** headroom under Discord 20 MB,
  `TenMb/FiftyMb/HundredMb`, `Custom` clamped 1..4096, `SmartTrim` → 19.0 MiB label
  "Smart-Trim", `Original` uses source kbps from file size ÷ duration),
  `video_kbps = max(300, round(target*1024²*8/secs/1000 − audio_kbps))`, prints
  `export plan: …` and emits `ExportPlanned` with an honest note (no file written yet).
  Verified: Discord20 4 s trim = 39654 kbps; UI default on 8.33 s clip = 18742 kbps.
- `OpenClipFolder` → `tray::open_folder_select` (`explorer.exe /select,"path"`) for a clip,
  `tray::open_folder` for the folder.
- Thumbnails: `encoder_mft::grab_thumbnail_rgba(path, max_w)` (`crates/encoder-mft/src/
  thumb.rs`) uses `IMFSourceReader` with `MFVideoFormat_RGB32` on
  `MF_SOURCE_READER_FIRST_VIDEO_STREAM`, reads `MF_MT_FRAME_SIZE` +
  `MF_MT_DEFAULT_STRIDE` (negative stride = bottom-up) and nearest-downscales to RGBA.
  `src-tauri` `clip_thumbnail(path, maxW)` encodes PNG (`png` crate) + hand-rolled base64
  → `data:image/png;base64,…`; the UI falls back to a clean poster icon on any error.
- Video preview: Tauri `assetProtocol` enabled (`tauri` feature `protocol-asset`,
  `tauri.conf.json` `security.assetProtocol: { enable: true, scope: ["**"] }`), CSP adds
  `media-src 'self' blob: asset: http://asset.localhost` and
  `img-src … asset: http://asset.localhost`. UI uses `convertFileSrc(clip.path)` in
  `<video>`; H.264 MP4 plays in WebView2 on this Win10 box.
- `src-tauri/src/clips.rs` also implements real `CF_HDROP` clipboard copy
  (`copy_clip_to_clipboard(path)`): 20-byte DROPFILES header (pFiles=20, fWide=TRUE) + UTF-16
  path + double NUL, `OpenClipboard(None)`/`EmptyClipboard`/`GlobalAlloc(GMEM_MOVEABLE)`/
  `SetClipboardData(CF_HDROP, …)` (`CF_HDROP` lives in **Win32::System::Ole**, `GlobalFree`
  in **Win32::Foundation**, `HGLOBAL` wrapper needed for free). Verified live:
  `Get-Clipboard -Format FileDropList` returned the clip path after clicking Copy.
- UI: `views/LibraryView.tsx` (search + All/Pinned/Bookmarked pills, responsive
  `repeat(auto-fill,minmax(264px,1fr))` grid, MF thumbnail with duration/audio-count/pin/
  bookmark badges, Open in Editor · Pin/Unpin · Open Folder · Copy · Delete with inline
  `Delete this clip?` confirm; clipboard copy toasts) and `views/EditorView.tsx` (HTML5
  video preview with custom transport: play/pause, tabular time `mm:ss.d`, seek slider,
  speed cycle 1→1.5→2→0.5×, playback clamped to trim; interactive crop box with move + 4
  corner handles, aspect presets Free/16:9/21:9→16:9/9:16/1:1 (`21:9 → 16:9` = 21/9 crop
  region, note shown in plan), exact source-pixel readout + Reset; trim timeline with
  draggable in/out handles (keyboard ←/→, Shift = 1 s) that seek the preview live and show
  In/Out/Selected; audio mixer rows labelled `Mic` for the last track and `App 1..n` for
  the rest with M/S toggles + 0–200 % volume slider + "Silent" state, honest note that
  WebView2 preview decodes track 0 only; Export modal with trim/crop/audio summary, 7
  target presets + Custom MB, live `≈ N kbps` estimate, typed `ExportClip` submit).
  Sidebar Library is enabled; Editor enables once a clip is chosen; `App.tsx` keeps the
  editor clip fresh from `clips`. Buttons 0.97 press scale, sliders use `.range` (1.12×
  thumb stretch), modal 180 ms ease-out (`modal-in`) over 150 ms overlay.
- Live verification (`D:\leapa-test\ui4c-probe.ps1`, shots `overlay-shot\ui4c_*.png`, real
  clips copied from `clips-4a`): ListClips enriched fields; GetClipTracks 2 tracks /
  48 kHz / stereo; PinClip persisted; ExportClip Discord20 39654 kbps, Custom 5 MB
  4649 kbps; invalid id + missing clip errors; DeleteClip removed file + emitted event;
  Library rendered with MF thumbnail (colour variety 108 in the card thumb region);
  CF_HDROP clipboard contained the clip path; Editor rendered the video frame (variety 472)
  and daemon logged `clip probe: … 8.33s 2 audio track(s)`; Export modal opened over the
  dimmed page (sidebar surface 17→8), clicking the violet Export button (client 784, 668)
  produced `export plan: … target=Discord 20 MB trim=8.33s crop=full audio=2/2 tracks →
  video 18742 kbps` and the toast; destroy-on-close 1→0 WebView2 children.

## CRITICAL real export backend invariants (Slice 5a, verified on AMD RX 9060 XT / Win10 19045)

- `crates/clip-processor` is now the real exporter on `ffmpeg-sidecar = "2.7.1"`
  (still **explicit user exports only — never in the live capture loop**). Pure
  builders + tests in `lib.rs`; execution in `export.rs`.
- FFmpeg resolver order (`resolve_ffmpeg(cache_dir)`): `LEAPA_FFMPEG` env → exe dir
  `ffmpeg.exe` / `ffmpeg/ffmpeg.exe` / `ffmpeg/bin/ffmpeg.exe` (bundled LGPL copy) → cache
  `<config dir>/ffmpeg/ffmpeg.exe` → PATH. Missing → daemon worker runs
  `download_ffmpeg(cache_dir)` and streams `ExportProgress` stages
  `Downloading ffmpeg` / `Unpacking ffmpeg`.
- Download URLs: **primary = BtbN LGPL build**
  `https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-lgpl.zip`
  (GitHub CDN, ~4 MB/s here, LGPL), fallback = ffmpeg-sidecar default gyan.dev essentials
  (GPL, throttled to ~50 KB/s on this network — never rely on it for tests). Uses
  `ffmpeg_sidecar::download::download_ffmpeg_package_with_progress` +
  `unpack_ffmpeg_without_extras`; verify `cache_dir/ffmpeg.exe` exists afterwards.
  `download_ffmpeg` takes `impl FnMut` but ffmpeg-sidecar wants `Fn` → `RefCell` wrapper.
- **The LGPL build has NO libx264** (it has `h264_amf`, `h264_nvenc`, `h264_qsv`,
  `h264_mf`, `libopenh264`, and native `aac`). `export.rs` probes
  `ffmpeg -hide_banner -encoders` (via ffmpeg-sidecar, stdout+stderr) and selects:
  `libx264` → 2-pass VBR (`mode:"two-pass"`, exact size, up to 3 attempts with 0.88×
  retry); otherwise hardware H.264 in order `h264_amf, h264_nvenc, h264_qsv, h264_mf,
  libopenh264` (`mode:"hw-bitrate"`, `-c:v <enc> -b:v <kbps>k -pix_fmt yuv420p`, up to 4
  attempts with 0.88× retry while the file exceeds the cap; reported `video_kbps` is the
  REAL average from file size, since AMF undershoots static content). No usable encoder →
  clean `ExportFailed`.
- Size math is **decimal MB**: `target_bytes = mb * 1_000_000` (Discord20 = 19.0 MB =
  19 000 000 B), `target_bitrate_kbps = (mb * 8000 / dur_s) - audio_kbps`. Daemon's
  `ExportPlanned` estimate now uses the same clip-processor helpers (it previously used
  MiB). 0.88× retry: `retry_kbps = round(kbps * 0.88).max(100)`; `overshoots(size, cap)`.
- Crop: `clamp_crop` forces even x/y/w/h inside the frame; `effective_crop_filter` applies
  clamp → optional `center_to_ratio` (even, centred) → `crop=w:h:x:y`. **21:9 → 16:9 fix:**
  `IpcCommand::ExportClip` gained `target_aspect: Option<(u32,u32)>`; the UI sends
  `[16, 9]` when the 21:9 preset is selected (the box stays 21:9 for framing) and the
  processor centre-crops it to true 16:9 (e.g. 1920×822 → 1460×822 at x=230).
- Audio: `plan_mix` applies mute / solo (if any audible solo, others silent) / gain
  (0–200 %, 0 % = silent); `audio_mix_filter` mixes audible tracks into one stereo 48 kHz
  `[aout]` (`volume` → `amix normalize=0` → `alimiter=limit=0.97` → `aresample=48000`);
  all-silent → `anullsrc`. Single track = `volume` + `aresample`. Encoded AAC-LC
  `-b:a <per_track>k -ar 48000 -ac 2`. Original + default mix + >1 tracks sets
  `keep_tracks` (each recorded `0:a:i` mapped and re-encoded separately).
- `mode` values: `remux` (Original, untouched, default mix, no crop → `-c copy` +
  faststart), `smart-trim`, `two-pass`, `hw-bitrate`, `single-pass`. All outputs:
  `-movflags +faststart -f mp4` (H.264 + AAC).
- Smart-Trim hybrid (`plan_smart_trim`): only for Original + trimmed + no crop filter +
  mixed single-track (not `keep_tracks`); keyframes from `clip_keyframes()` (mp4 demux
  sync samples → seconds, e.g. `[0,2,4,6,8]`). Head `[start, next keyframe)` and tail
  `[last keyframe, end)` re-encoded to MPEG-TS with the chosen encoder; middle
  `[k1, k2)` `-c:v copy` to TS; audio seam re-encoded once over `[start, end)` as m4a;
  concat demuxer (`file '...'` forward slashes) + audio → MP4 `-c copy` faststart. Any
  failure falls back cleanly to the full re-encode path (logged).
- Daemon: `ExportClip` validates (invalid crop/trim → `export_invalid`), enforces ONE
  export at a time (`export_busy` → `Error{code:"export_busy"}`), emits `ExportPlanned`,
  then runs a worker thread. Output is written to `<temp>/export/work_<id>.mp4` and
  atomically moved to `clips_dir/<stem>_<tag>[_n].mp4` on success (never shows partial
  files in Library). Events: `ExportProgress{clip_id, percent, stage, detail}`,
  `ExportFinished{clip_id, output_path, size_bytes, video_kbps, audio_kbps, passes, mode,
  over_cap, target_label}`, `ExportFailed{clip_id, message}`, `ExportCanceled{clip_id}`.
  `CancelExport{clip_id}` sets the flag → ffmpeg child killed/reaped, temp removed.
- UI Export modal: form → progress (percent, stage, detail, Cancel export) → done
  (size, real kbps, mode, target; **Copy file** = CF_HDROP via `copyClipToClipboard` of
  the exported path; Done). Transcript lives in `ui/src/views/EditorView.tsx`.
- Live verification (`D:\leapa-test\ui5a-probe.ps1`, real clip from `clips-4a`):
  first export downloaded + unpacked FFmpeg via BtbN LGPL in ~45 s; Discord20 + trim
  1–6.5 s + crop 1280×720@320,180 + track 1 muted → `mode=hw-bitrate`, 474 137 B
  (≤ 19 000 000), 1280×720, 5.50 s, H.264 High + AAC 48 kHz stereo, `moov@36 < mdat@6144`
  (faststart), `ffmpeg -v error -f null -` clean; 22k progress events streamed while
  downloading (refcount per 119.5 MB) and 4 progress lines for the encode; Original +
  trim 2–7 s + mixed audio → `mode=smart-trim`, 2 403 616 B, 5.00 s, decode clean;
  `ExportClip` + `CancelExport` back-to-back → `export canceled`, no file, no temp
  leftovers; crop outside frame → `export_invalid`. `examples/keyframes.rs` in
  replay-buffer prints keyframe times for smart-trim debugging.
- Honest limits: with the LGPL download (no libx264) exact size-fill is not guaranteed —
  AMD AMF massively undershoots near-static desktop captures (474 KB vs 19 MB cap), so
  the cap is always respected but files can come out smaller; bundling/PATH-ing an ffmpeg
  with libx264 switches to true 2-pass. The `SmartTrim` target preset currently uses the
  19.0 MB bitrate path (no automatic silence/quiet-section detection yet — v2).

## CRITICAL pairing / autostart / installer invariants (Slice 5b, v1.0.0)

- **Single-app lifecycle**: `Leapa.exe` (`src-tauri` shell) calls `ensure_daemon_running()`
  in Tauri `setup()` *before* the bridge starts: if `\\.\pipe\leapa-daemon` cannot be
  opened it spawns `leapa-daemon.exe --config <cfg>` with `CREATE_NO_WINDOW`
  (0x0800_0000) and `Stdio::null()` (inherited stdout pipes hang a parent that captures
  output — bit the probe). Daemon candidates: `LEAPA_DAEMON_EXE` env → sibling
  `leapa-daemon.exe` (installer layout) → `<exe>/../../../target/{debug,release}/
  leapa-daemon.exe` (cargo dev layout: shell lives in `src-tauri/target/<profile>`).
  Config: `LEAPA_DAEMON_CONFIG` override, else
  `%LOCALAPPDATA%\app.leapa.desktop\leapa-config.json`.
- Closing the shell (X) still destroys the window and exits the shell process with 0
  `msedgewebview2.exe` children while the daemon keeps running in the tray (verified).
- **Tray "Open App"** (`app_daemon::pairing::focus_or_launch_app`): `EnumWindows` for a
  window with class `Tauri Window` and title `Leapa` → `ShowWindow(SW_RESTORE)` +
  `SetForegroundWindow` ("focused existing window"); otherwise spawn the first existing
  candidate from `app_exe_candidates(daemon_exe)`: `LEAPA_APP_EXE` env → sibling
  `Leapa.exe` → sibling `leapa-shell.exe` → `../../src-tauri/target/{release,debug}/
  leapa-shell.exe` (dev; daemon is in `<repo>/target/debug`), with `Stdio::null()` +
  `CREATE_NO_WINDOW`. Probe: `cargo run -p app-daemon --example open_app`.
- **Start minimized with Windows** (`app_daemon::autostart`, feature
  `Win32_System_Registry`): `IpcCommand::SetStartWithWindows { enabled }` writes /
  removes `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` value `Leapa` =
  `"<current daemon exe>"` (per-user, no admin) and persists `Config.start_with_windows`.
  On startup, if the flag is set, the Run entry is re-ensured for the current exe
  (survives reinstalls/moves). Registry APIs return `WIN32_ERROR` (compare `.0` to
  `ERROR_SUCCESS`; `RegDeleteValueW` 2 = not found is OK). UI: Settings → Hotkeys &
  Overlay → "Startup" card. Toggling on this dev box leaves a real HKCU value — the probe
  always turns it back off.
- **Crash recovery**: `engine::run` prunes orphan `<temp_dir>\segments` and
  `<temp_dir>\export` (previous crashed run) before recreating them empty
  (`recovery: pruning orphan temp folder …`). Shutdown / `--run-seconds` / Ctrl+C handler
  path: sets every active export cancel flag (exports map) → ffmpeg children exit,
  finalizes the active segment (empty-sink guard), joins audio tracks, removes
  `temp\segments`, prints `=== leapa-daemon stopped ===`.
- **Settings → Hotkeys & Overlay** also carries the FSO note: Windows Fullscreen
  Optimizations present most "Fullscreen" games as flip-model borderless → safe layered
  overlay with zero injection; only legacy Exclusive Fullscreen (or FSO disabled) hides
  the toast while recording/hotkeys/tray/chime keep working.
- `docs/ANTI_CHEAT_POLICY.md`: allowed-API table extended (ShellExecuteW, Shell_NotifyIconW,
  HKCU Run, CF_HDROP) and a **future v2.0 allowlisted hook-plugin interface** section
  documented as design-only (disabled by default; nothing compiled in v1.0).
- `docs/RELEASE_AND_SIGNING.md`: full v1.0 checklist — build commands, installer table,
  FFmpeg LGPL compliance (BtbN LGPL primary URL, bundled-next-to-exe preference, license
  files + source offer, no libx264 note, record version/commit/SHA-256), OV Authenticode
  signing steps for a worldwide publisher (CA choice outside US/CA/EU/UK, hardware
  token/cloud HSM, `signtool /fd sha256 /tr … /td sha256`, Tauri cert config), Microsoft
  WDSI/SmartScreen false-positive checklist, Win10 22H2 / Win11 QA matrix.
- **Installer build (v1.0.0)**: versions are 1.0.0 in root `Cargo.toml`
  (`[workspace.package]`), `src-tauri/Cargo.toml`, `tauri.conf.json`, `ui/package.json`.
  Tauri CLI is a devDependency (`npm i -D @tauri-apps/cli` → `ui/node_modules/.bin/tauri`),
  not cargo-tauri. `tauri.conf.json` `bundle.externalBin = ["binaries/leapa-daemon"]`
  and the file `src-tauri/binaries/leapa-daemon-x86_64-pc-windows-msvc.exe` (release
  daemon copy; directory is git-ignored) MUST exist before ANY shell build/check —
  tauri-build fails otherwise. `beforeBuildCommand` runs with cwd = repo root
  (`D:\overlay`), so it is `npm --prefix ui run build` (the old `../ui` resolved to
  `D:\ui` and failed). Build command:
  `cd src-tauri; $env:CARGO_HOME='D:\cargo'; $env:LOCALAPPDATA='D:\leapa-test\localappdata';
  ui\node_modules\.bin\tauri.cmd build` — redirecting LOCALAPPDATA keeps the WiX/NSIS
  tool downloads (github.com releases) off the nearly-full C: drive; release compile of
  the shell workspace takes ~3–4 min, release daemon ~2 min (root profile: fat LTO).
  Artifacts: `src-tauri\target\release\bundle\msi\Leapa_1.0.0_x64_en-US.msi` (5.84 MiB)
  and `src-tauri\target\release\bundle\nsis\Leapa_1.0.0_x64-setup.exe` (3.86 MiB);
  both are unsigned until an OV certificate is configured.
- Live verification (`D:\leapa-test\ui5b-probe.ps1`): orphan `segments/seg_orphan_99.mp4`
  + `export/work_orphan.mp4` pruned at startup (2 log lines, dirs recreated empty);
  `SetStartWithWindows true` → `HKCU\…\Run\Leapa` = quoted daemon path + config true,
  `false` → value removed + config false; graceful `--run-seconds 9` with replay on
  exits clean (`leapa-daemon stopped`, `temp\segments` removed, stderr empty);
  launching `leapa-shell.exe` with no daemon auto-starts `leapa-daemon.exe --config …`
  and the UI reaches "Daemon connected" (68 emerald px in the sidebar dot);
  closing the shell → shell exited, WebView2 children 1 → 0, daemon still running;
  `open_app` example → `launched …leapa-shell.exe` then `focused existing window`;
  closing that shell leaves the daemon running.

## CRITICAL v1.0.0 hotfix invariants (post-install bugfix pass, verified on AMD RX 9060 XT / Win10 19045)

- **Encoder rate control (bug: 88.8 s clip = 321 MB ≈ 28.9 Mbps with `bitrate_kbps: 15000`
  in config.json).** `MF_MT_AVG_BITRATE` on the output media type is only a hint; the AMD
  AMF hardware MFT defaults to an unbounded mode and overshoots ~1.9×. `H264SinkWriter::new`
  now passes an `IMFAttributes` encoder-parameter store as the THIRD argument of
  `SetInputMediaType`: `CODECAPI_AVEncCommonRateControlMode = eAVEncCommonRateControlMode_CBR`,
  `CODECAPI_AVEncCommonMeanBitRate = bitrate_kbps*1000`,
  `CODECAPI_AVEncCommonMaxBitRate = 1.1 × mean`, `CODECAPI_AVEncMPVGOPSize =
  round(fps * gop_seconds)`. If the encoder rejects the store, retry with `None` (logged).
  Probe: `cargo run -p encoder-mft --example bitrate_probe -- 12000 6 60` (noise frames).
  Measured: PeakConstrainedVBR 1.27–1.64×; **CBR 1.03–1.07×** (12 Mbps → 12.4–12.5 Mbps);
  real daemon capture/save at 12 Mbps → 12.3 Mbps. Default `bitrate_kbps` is now
  `DEFAULT_BITRATE_KBPS = 12_000` (~135 MB per 90 s) instead of 8 Mbps.
- **Thumbnails (bug: no thumbnail on the 320 MB clip).** Root cause was NOT file size: the
  Win10 H.264 decoder MFT rejects `SetCurrentMediaType(RGB32)` with `0xC00D36B4`
  (`MF_E_INVALIDMEDIATYPE`) and the UI swallowed the error → poster fallback everywhere.
  `encoder_mft::thumb` now requests **NV12** (decoder-native) first and converts with its
  own BT.709 limited-range NV12→RGBA (`downscale_nv12`, negative-stride aware), falls back
  to RGB32 only if NV12 is refused, retries once (fresh reader) and returns/logs the exact
  HRESULT (`eprintln!("thumbnail: …")`). UI logs `console.warn` on failure. Probe:
  `cargo run -p encoder-mft --example thumb_probe -- <clip> [out.png]` → real clip OK
  320×181, Library card variety 251.
- **"0 audio tracks" on a freshly saved clip.** Two-part cause: (a) daemon `save_clip`
  only refreshed its internal snapshot and never emitted a `Snapshot`/`Clips` event; (b)
  `src-tauri` bridge fabricated a placeholder `ClipSummary` on `ClipSaved` with
  `audio_tracks: 0`, and `daemon_state` polls returned that cache. Fix: daemon calls
  `notify_changed()` after saving; the bridge handles `IpcEvent::Clips`, and after
  `ClipSaved` immediately writes `"ListClips"\n` on the pipe so the enriched list
  (duration / width×height / audio_tracks) replaces the provisional entry within ms.
- **Window shrink saved ~160 s (bug 4).** `ReplayRing::export_windowed(path, window_seconds)`
  + `window_start_index` (newest suffix whose cumulative duration ≤ window, always ≥ 1
  segment) and `merge_from`/`merge_audio_from(start_idx)` back it; `enforce_limits` is now
  `pub`. `save_clip` calls `ring.enforce_limits()` then
  `ring.export_windowed(&path, cfg.replay_duration_secs)`; `SetReplayDuration` (IPC +
  quick panel) calls `enforce_limits()` explicitly after `set_window`. A pinned bookmark
  head still blocks eviction (by design) but the export is capped: live test pinned a
  ~16 s buffer, shrank to the 10 s minimum (`MIN_REPLAY_SECS` clamps 4 s → 10 s!) and the
  saved clip was 9.07 s. Unit test covers pinned + windowed export.
- **Startup amber "Encoder warning · DXGI call failed: no duplication session".**
  capture-engine left `duplication = None` when an ACCESS_LOST re-acquire failed, and
  nothing ever re-acquired; both `capture()` and `capture_nv12()` now self-heal
  (`if duplication.is_none() { acquire_duplication()? }`), ACCESS_LOST re-acquire
  failures are swallowed (retry next tick, `Ok(None)`), and the daemon gates toasts with
  `CaptureErrorGate`: `EncoderWarning` only after ≥ 3 s of continuous failure, exactly
  once per streak, reset on any successful tick (unit-tested with explicit `Instant`s).
- **Sliders snapping back (bug 3).** `Controls::Slider` keeps a local draft
  (`draft`/`draftRef`) that wins over the `value` prop while pointer-dragging or
  keyboard-tuning; commits on pointerup/pointercancel/lostpointercapture/arrow-keyup/blur;
  after commit the draft is held until the server value echoes it (or 2.5 s) so the 1 Hz
  Stats/Snapshot stream never pushes the thumb back. `NumberField` ignores remote updates
  while focused and while a committed value is pending (Escape restores).
- **Folder picker spinner stuck (bug 5).** Root cause: `useDaemon` kept only a single
  `lastEvent` slot; when `Snapshot`/`Stats` arrived in the same React batch right after
  `FolderPicked`, the intermediate event was dropped. `useDaemon` now appends every event
  to an ordered feed (`events: {evt, seq}[]`, max 64) and views drain it with
  `useEventFeed(events, cb)` (`ui/src/lib/events.ts`), which starts at the feed's current
  tail on mount. Folder `Error{code:"folder_failed"}` also clears the pending state.
- **Memory breakdown (bug 1 UI).** `DaemonStats.app_memory_bytes` (daemon working set via
  `GetProcessMemoryInfo(GetCurrentProcess())`, `#[serde(default)]`, mirrored in
  `ui/src/ipc.ts` and test literals); Home buffer card shows `App ≈ X MB + Replay buffer ≈
  Y MB` with a calm note that the ring is not a leak. Live: app 173 MB (debug build),
  buffer 17.6 MB after 16 s @ 12 Mbps.
- **Fresh-install defaults (bug 7).** `default_clips_dir()` =
  `%USERPROFILE%\Videos\Leapa` (used by `Config::default()` and the empty-path sanitizer;
  old configs keep their `clips_dir`). `leapa-daemon` `main.rs` has
  `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` so the release
  daemon no longer spawns a console/conhost. (The old installed config on this box had
  `clips_dir` pointing at `F:\Moved Clips…`; fresh installs now get Videos\Leapa.)
- Released as **v1.0.1** (versions bumped in root `Cargo.toml`, `src-tauri/Cargo.toml`,
  `tauri.conf.json`, `ui/package.json`). Installer artifacts: `Leapa_1.0.1_x64-setup.exe`
  3.86 MB SHA-256 `5F586C3A2124623FABB20B4AF208075CF23EE2B83928D856C51B5C5BB6DDD9BB`;
  `Leapa_1.0.1_x64_en-US.msi` 5.84 MB SHA-256
  `954D1D58AFF684C674362BE907F2F2C25BBD3219137F56192E15581CC06929DE`.

## Slice workflow

Each feature is a compiling, tested vertical slice:
1. Add the crate's real deps (uncomment in its Cargo.toml).
2. Implement the FFI/logic behind the existing trait/type.
3. Add unit tests; keep `cargo check`/`test`/`clippy` green.
4. Do not leave `NotImplemented` errors in a merged slice.
