# Leapa

Lightweight Windows 10/11 instant-replay & clipping desktop app.

- **Engine:** native Rust (`crates/`) — capture (WGC / DXGI), audio (WASAPI
  process loopback), hardware encoding (Media Foundation MFT), replay ring
  buffer, overlay, and a headless daemon.
- **Shell/UI:** Tauri v2 + React 19 + TypeScript + Tailwind (`src-tauri/`, `ui/`).
  The editor webview is destroyed on close and lazily recreated, so idle
  footprint stays small during gameplay.
- **Anti-cheat posture:** out-of-process only. No DLL injection, no Present/SwapChain
  hooks, no kernel drivers, no `ReadProcessMemory`, no input synthesis, no
  low-level hooks. See `docs/ANTI_CHEAT_POLICY.md`.

> Status: **scaffold**. The workspace, crate boundaries, IPC DTOs, config, CI
> gates and docs are in place and the core Rust workspace compiles. Capture /
> encode / audio / UI logic are implemented as vertical slices (see `AGENTS.md`).

## Layout

```
crates/        core-types, os-win, capture-engine, audio-engine, encoder-mft,
               replay-buffer, clip-processor, overlay-win32, app-daemon
src-tauri/     Tauri v2 shell (standalone crate, built via `cargo tauri`)
ui/            React + TS + Tailwind editor & settings
docs/          ANTI_CHEAT_POLICY, AUDIO_PIPELINE, RELEASE_AND_SIGNING
```

## Build

```sh
cargo check                 # core engine workspace (fast, offline-friendly)
cargo test                  # unit tests
cargo deny check            # license / advisory / ban gates
# Full app (needs Node + WebView2 runtime):
#   npm --prefix ui ci && cargo tauri dev
```
