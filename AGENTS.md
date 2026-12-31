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

## Slice workflow

Each feature is a compiling, tested vertical slice:
1. Add the crate's real deps (uncomment in its Cargo.toml).
2. Implement the FFI/logic behind the existing trait/type.
3. Add unit tests; keep `cargo check`/`test`/`clippy` green.
4. Do not leave `NotImplemented` errors in a merged slice.
