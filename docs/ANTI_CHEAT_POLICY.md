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

## Forbidden (hard "never")

- `CreateRemoteThread`, `VirtualAllocEx`, DLL injection of any kind
- Hooking `IDXGISwapChain::Present`, `vkQueuePresentKHR`, or any D3D/Vulkan call
- Kernel/filter drivers, `DeviceIoControl` to game-facing drivers
- `ReadProcessMemory` / `WriteProcessMemory` on another process
- `SendInput` / `keybd_event` / `SetWindowsHookEx(WH_KEYBOARD_LL | WH_MOUSE_LL)`

`deny.toml` bans capture crates that use these techniques (`scrap`, `scap`,
`win_desktop_duplication`).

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
- Users are shown which titles are at-risk; Leapa never claims guaranteed invisibility.

## Windows Security / Defender

- Ship Authenticode-signed binaries (see `RELEASE_AND_SIGNING.md`).
- Submit samples to Microsoft WDSI to reduce false positives.
- Never bundle anything that resembles a driver or injector.
