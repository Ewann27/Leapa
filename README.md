<p align="center">
  <img src="docs/assets/leapa-banner.png" alt="Leapa — Lightweight, anti-cheat-safe instant replay for Windows 10 & 11" width="100%">
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-8B5CF6?style=flat" alt="Windows 10 | 11">
  <img src="https://img.shields.io/badge/Rust-2024%20%C2%B7%201.88%2B-27272A?style=flat&logo=rust&logoColor=white" alt="Rust 2024 · 1.88+">
  <img src="https://img.shields.io/badge/Tauri-v2-8B5CF6?style=flat&logo=tauri&logoColor=white" alt="Tauri v2">
  <img src="https://img.shields.io/badge/Installer-3.86%20MB-27272A?style=flat" alt="Installer 3.86 MB">
  <img src="https://img.shields.io/badge/Zero-Injection-10B981?style=flat" alt="Zero Injection">
  <img src="https://img.shields.io/badge/Release-v1.0.0-8B5CF6?style=flat" alt="Release v1.0.0">
</p>

<p align="center">
  Local-first instant replay and clipping for Windows 10 & 11.<br>
  No login, no ads, no telemetry — and <strong>0 WebView2 processes</strong> while you game.
</p>

---

## Leapa vs. the alternatives

| | **Leapa** | **ShadowPlay / AMD Software** | **Electron clippers** |
|---|---|---|---|
| **Per-App Audio Separation** | Yes — one AAC track per app plus microphone, mixed per track in the editor | Single capture mix | Usually a single mix or a virtual device |
| **Discord 20 MB Export** | Built in — targets 19.0 MB under the Discord 20 MB limit, with bitrate retries and faststart MP4 | Manual bitrate presets | Rarely built in; record, then compress elsewhere |
| **Background Footprint** | Native Rust daemon; the UI is a window you open and close, never resident during gameplay | Lightweight vendor overlay | Chromium + Node runtime stays resident (hundreds of MB) |
| **GPU Support** | AMD AMF (verified), NVIDIA NVENC / Intel QSV via the Media Foundation fallback chain, HEVC + AV1 capability detection, software H.264 fallback | Vendor-specific | Software or GPU via a bundled FFmpeg |
| **Ads / Login** | None. Fully offline-capable | Companion apps and accounts vary by vendor | Often account-bound, some with cloud upsells |
| **Anti-Cheat Safety** | Out-of-process only: no injection, no Present/SwapChain hooks, no kernel driver, no `ReadProcessMemory`, no `SendInput` | Out-of-process capture | Varies; some rely on overlay hooks |

---

## Features

**Capture & Buffer**
- DXGI Desktop Duplication (default on Windows 10) and Windows Graphics Capture.
- Rolling replay ring in RAM, on disk, or hybrid — 10 s to 10 min, saved as a clip with one hotkey.
- Media Foundation hardware H.264/HEVC encoding with automatic fallback and an honest GPU-capability check.

**Per-App Audio**
- WASAPI **process loopback**: each playing app becomes its own AAC-LC track, plus the microphone as its own track.
- Canonical 48 kHz stereo float32 capture; AAC bitrate snapped strictly to 96 / 128 / 160 / 192 kbps.
- Built-in mixer: Mute, Solo and 0–200 % volume per track, baked into the export.

**Built-In Editor**
- HTML5 preview with trim timeline (frame-accurate in/out), crop presets (Free, 16:9, 21:9 → true 16:9 center crop, 9:16, 1:1) with source-pixel readout.
- Typed export pipeline: Discord 20 MB (19.0 MB target), 10 / 50 / 100 MB, Custom MB, Original and Smart-Trim.
- Fast Smart-Trim re-encodes only the head and tail, stream-copies the middle and re-encodes the audio seam.
- Live export progress, cancel, auto-cleanup, and copy-to-clipboard (`CF_HDROP`) for pasting straight into Discord.

**Anti-Cheat & Privacy**
- 100% out-of-process: layered Win32 + Direct2D overlay, `RegisterHotKey`, `SHQueryUserNotificationState` — nothing is ever opened in or injected into a game process.
- No account, no telemetry, no background network activity. The only download is FFmpeg, on your first export.
- Full details in [docs/ANTI_CHEAT_POLICY.md](docs/ANTI_CHEAT_POLICY.md).

**Themes**
- Obsidian Violet (default), Midnight Slate, Graphite Amber, Minimal Daylight — Sora + Inter, tabular figures, live theme switching persisted to `config.json`.

---

## Screenshots

<table>
  <tr>
    <td width="50%"><img src="docs/assets/home.png" alt="Leapa Home / Live Status"><br><sub><strong>Home</strong> — live buffer bar, GPU encoder, audio tracks, WebView2 child count</sub></td>
    <td width="50%"><img src="docs/assets/settings.png" alt="Leapa Settings dashboard"><br><sub><strong>Settings</strong> — capture &amp; quality, storage, audio, hotkeys &amp; overlay, themes</sub></td>
  </tr>
  <tr>
    <td width="50%"><img src="docs/assets/library.png" alt="Leapa Clip Library"><br><sub><strong>Library</strong> — real Media Foundation thumbnails, pin/bookmark filters, cleanup-safe pinning</sub></td>
    <td width="50%"><img src="docs/assets/editor.png" alt="Leapa Multi-Track Editor"><br><sub><strong>Editor</strong> — trim, crop, per-track audio mixer and export plan</sub></td>
  </tr>
</table>

<p align="center"><img src="docs/assets/leapa-logo.svg" alt="Leapa" width="56"></p>

---

## Quick install

1. Download the Windows installer from [GitHub Releases (v1.0.0)](https://github.com/Ewann27/Leapa/releases/tag/v1.0.0):
   - `Leapa_1.0.0_x64-setup.exe` — NSIS installer, 3.86 MB (recommended)
   - `Leapa_1.0.0_x64_en-US.msi` — MSI package, 5.84 MB
2. Run the installer and launch **Leapa**. The tray daemon (`leapa-daemon.exe`) starts automatically and minimizes to the system tray if it is not already running.
3. Press a hotkey. That's it.

> **Honest notes for v1.0.0**
> - Installers are currently **unsigned**: Windows SmartScreen will warn until an OV certificate is configured and the build is submitted to Microsoft WDSI. The signing steps and false-positive checklist are in [docs/RELEASE_AND_SIGNING.md](docs/RELEASE_AND_SIGNING.md).
> - The installer does **not** bundle FFmpeg. On the first export Leapa looks for a bundled `ffmpeg.exe` next to the app, a local cache, or `PATH`; if none is found it downloads a portable **LGPL** FFmpeg build with visible progress. Drop an LGPL `ffmpeg.exe` next to `Leapa.exe` for fully offline exports.

### Default hotkeys

| Action | Shortcut |
|---|---|
| Save clip | `Ctrl+Alt+S` |
| Drop bookmark | `Ctrl+Alt+B` |
| Toggle replay | `Ctrl+Alt+R` |
| Toggle microphone | `Ctrl+Alt+M` |
| Quick panel | `Ctrl+Alt+Q` |

All five are rebindable in **Settings → Hotkeys & Overlay**, with live conflict warnings.

---

## Anti-cheat transparency

Leapa is designed to be safe alongside online games by never participating in a game's process.

**Safe, documented OS APIs Leapa uses**

- DXGI Desktop Duplication and Windows Graphics Capture
- WASAPI render-device loopback and WASAPI process loopback
- `RegisterHotKey` for global shortcuts
- Layered Win32 overlay windows drawn with Direct2D
- `SHQueryUserNotificationState` for game detection
- `Shell_NotifyIconW` (tray), `ShellExecuteW` (open folders), `CF_HDROP` (explicit copy), `HKCU\...\Run` (opt-in autostart only)

**What Leapa never does**

- No DLL injection, `CreateRemoteThread`, or `VirtualAllocEx`
- No DirectX / Vulkan `Present` or `SwapChain` hooks
- No kernel or filter drivers
- No `ReadProcessMemory` / `WriteProcessMemory` on games
- No `SendInput` or low-level keyboard / mouse hooks

Full policy, fullscreen-optimizations behaviour and the future v2.0 hook-plugin note (design-only, not implemented in v1.0): [docs/ANTI_CHEAT_POLICY.md](docs/ANTI_CHEAT_POLICY.md).

---

## Build from source

Requirements: Windows 10/11 x64, Rust 1.88+ (edition 2024), Visual Studio Build Tools (MSVC), Node.js 20+, WebView2 Runtime.

```powershell
# 1. Core engine workspace
cargo check --workspace
cargo test --workspace

# 2. UI + Tauri shell
npm --prefix ui install
npm --prefix ui run build

# 3. Sidecar daemon for the shell bundle
cargo build --release -p app-daemon --bin leapa-daemon
New-Item -ItemType Directory -Force src-tauri\binaries | Out-Null
Copy-Item target\release\leapa-daemon.exe `
  src-tauri\binaries\leapa-daemon-x86_64-pc-windows-msvc.exe

# 4. Run or package
Push-Location src-tauri
cargo build                      # debug shell (leapa-shell.exe)
npx tauri build                  # MSI + NSIS installers under target\release\bundle\
Pop-Location
```

`src-tauri\target\release\bundle\nsis\Leapa_1.0.0_x64-setup.exe` is the NSIS installer; `bundle\msi\Leapa_1.0.0_x64_en-US.msi` is the MSI. See [docs/RELEASE_AND_SIGNING.md](docs/RELEASE_AND_SIGNING.md) for the full release checklist.

### Workspace map

| Path | What it does |
|---|---|
| `crates/core-types` | Shared IPC, config and media DTOs (mirrored in `ui/src/ipc.ts`) |
| `crates/os-win` | Monitor enumeration, GPU vendor, `RegisterHotKey`, DPI helpers |
| `crates/capture-engine` | DXGI Desktop Duplication, Windows Graphics Capture, NV12 scaling, cursor compositing |
| `crates/audio-engine` | WASAPI render loopback, process loopback, microphone capture, timeline |
| `crates/encoder-mft` | Media Foundation H.264/HEVC sink writer, AAC-LC track writer, MF thumbnails |
| `crates/replay-buffer` | Replay ring (RAM/Disk/Hybrid) and multi-track MP4 stitcher |
| `crates/clip-processor` | On-demand FFmpeg export: trim, crop, audio mix, target-size compression |
| `crates/overlay-win32` | Layered Direct2D toast, quick panel, toast position picker |
| `crates/app-daemon` | Headless orchestrator: engine loop, tray, quota cleaner, config, named-pipe IPC |
| `src-tauri` | Tauri v2 shell (bridge to `\\.\pipe\leapa-daemon`, palette, clipboard, thumbnails) |
| `ui` | React 19 + TypeScript + Tailwind interface (Home, Settings, Library, Editor) |

Architecture and process/threading model: [ARCHITECTURE.md](ARCHITECTURE.md). Engineering invariants and build gates: [AGENTS.md](AGENTS.md). Audio pipeline details: [docs/AUDIO_PIPELINE.md](docs/AUDIO_PIPELINE.md).

---

## License & FFmpeg notice

- Leapa source code is licensed under **MIT OR Apache-2.0** (see `Cargo.toml`).
- Leapa does **not** link FFmpeg into its binaries. Exports spawn a separate `ffmpeg.exe` process on explicit user action (`ffmpeg-sidecar`). The auto-downloaded build is the **LGPL** BtbN FFmpeg build; if you redistribute a GPL FFmpeg build alongside Leapa, include that build's license text and source offer as described in [docs/RELEASE_AND_SIGNING.md](docs/RELEASE_AND_SIGNING.md).
- Leapa is an independent project and is not affiliated with NVIDIA, AMD, Intel, Discord, or Microsoft.
