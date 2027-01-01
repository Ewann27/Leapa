# Anti-Cheat Policy

Leapa is **100% out-of-process**. It captures and overlays using only documented,
user-mode OS APIs. It never touches a game process's memory or input pipeline.

## Allowed API allowlist

| Purpose        | APIs (allowed)                                                        |
|----------------|----------------------------------------------------------------------|
| Video capture  | Windows Graphics Capture, `IDXGIOutputDuplication` (Desktop Duplication) |
| Audio capture  | WASAPI render loopback, WASAPI **process** loopback (`AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS`) |
| Hotkeys        | `RegisterHotKey` / `UnregisterHotKey`                                |
| Game detection | `SHQueryUserNotificationState`, `GetForegroundWindow`, `GetWindowRect`, process name via `QueryFullProcessImageName` |
| Overlay        | `CreateWindowEx` (layered/topmost/noactivate/toolwindow) + Direct2D  |
| Small helpers  | `ShellExecuteW` (open folders / Explorer select), `Shell_NotifyIconW` (tray), `RegCreateKeyExW` on **HKCU** only for the opt-in Run entry, `OpenClipboard`/`CF_HDROP` for the explicit "Copy to clipboard" action |

## Forbidden (hard "never")

- `CreateRemoteThread`, `VirtualAllocEx`, DLL injection of any kind
- Hooking `IDXGISwapChain::Present`, `vkQueuePresentKHR`, or any D3D/Vulkan call
- Kernel/filter drivers, `DeviceIoControl` to game-facing drivers
- `ReadProcessMemory` / `WriteProcessMemory` on another process
- `SendInput` / `keybd_event` / `SetWindowsHookEx(WH_KEYBOARD_LL | WH_MOUSE_LL)`

`deny.toml` bans capture crates that use these techniques (`scrap`, `scap`,
`win_desktop_duplication`). `ffmpeg-sidecar` is allowed only because it spawns a
separate `ffmpeg.exe` process on explicit export actions — it is never loaded into
Leapa's process or any game process.

## Honest limitations (not "100% undetectable")

Being out-of-process is **necessary but not sufficient** to be invisible to every
anti-cheat. Some anti-cheats heuristically flag:

- Desktop duplication sessions running while a protected game is focused.
- Topmost, click-through overlay windows.

Mitigations in Leapa:

- **Anti-Cheat Safe Mode** (default ON for allowlisted titles): suppresses the overlay
  during fullscreen gameplay, uses a non-excluded layered window (we do NOT set
  `WDA_EXCLUDEFROMCAPTURE` because that itself is a detection signal), and can pause
  capture on demand.
- Overlay HUD windows (`overlay-win32`) are raw Win32 layered popups created with
  `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOREDIRECTIONBITMAP`
  (`SetWindowDisplayAffinity` is never called). They never take focus from the game;
  the toast is permanently click-through (`WS_EX_TRANSPARENT`), and the interactive
  toast position picker and quick-settings panel strip `WS_EX_TRANSPARENT` only while
  they are open, restoring click-through (and `WS_EX_NOACTIVATE`) immediately on
  confirm/cancel/dismiss. Input is read with `GetCursorPos` / `GetAsyncKeyState`; the
  app never synthesizes input.
- Users are shown which titles are at-risk; Leapa never claims guaranteed invisibility.

## Fullscreen presentation (v1.0 behaviour)

On Windows 10/11 almost every "Fullscreen" game actually runs through **Fullscreen
Optimizations (FSO)**: the game gets a flip-model borderless swapchain, so Leapa's
ordinary layered overlay is composited on top **without any injection or hooks**. Only
legacy **Exclusive Fullscreen** (or a title where the user disabled FSO) bypasses the
DWM composition and hides the visual toast. In that case recording, hotkeys, the tray
icon and the confirmation chime keep working; the Settings → Hotkeys & Overlay tab
states this plainly.

## Future v2.0 allowlisted hook-plugin interface — NOT implemented in v1.0

> Status: **design note only.** v1.0 contains no hooking, no DLL injection, no
> `Present` interception and no plugin loader. Nothing in this section is compiled or
> shipped in v1.0.

Some titles refuse any overlay while in exclusive fullscreen. For a later **v2.0**
major release (strictly **disabled by default**, opt-in per game, separate download),
we may define a narrow, auditable **allowlisted hook-plugin interface** so a game's own
sanctioned overlay path can be used instead of a generic Present hook:

- **Opt-in only**: off by default; the user must enable it per allowlisted title and
  accept a clear warning; protected/online titles are never allowlisted.
- **Curated allowlist**: only titles whose publisher explicitly permits overlays, with
  a signed list shipped and updated out-of-band; no generic "hook any process" button.
- **Narrow ABI**: plugin interface limited to frame-timing notifications and a
  pre-composited overlay texture; no memory reads/writes, no input APIs.
- **Process isolation**: any injected helper would be a separately signed component
  loaded only into the explicit allowlist target, with its own consent screen and
  uninstall entry; Leapa's default capture/overlay path stays out-of-process.
- **Transparency**: the Settings → Hotkeys & Overlay → Anti-cheat transparency card
  must list the active plugin (if any) and the injected module's hash.
- **Never** kernel drivers, `ReadProcessMemory` on game memory, input synthesis, or
  silent auto-injection.

Any future implementation must update this document, `AGENTS.md` invariants and the
in-app transparency card in the same change.

## Windows Security / Defender

- Ship Authenticode-signed binaries (see `RELEASE_AND_SIGNING.md`).
- Submit samples to Microsoft WDSI to reduce false positives.
- Never bundle anything that resembles a driver or injector.
