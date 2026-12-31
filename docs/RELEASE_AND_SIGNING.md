# Release & Signing

## Code signing

- Sign all binaries with an **OV/EV Authenticode** certificate (`signtum`/`osslsigncode`).
- Sign the MSI/NSIS installers produced by `cargo tauri build`.
- Timestamp signatures so they remain valid after cert expiry.

## Windows Defender SmartScreen (WDSI)

- Unsigned or low-reputation installers trigger SmartScreen warnings.
- Submit each release to Microsoft for reputation building; keep the EV cert to
  shorten the WDSI warm-up.
- Provide a clear uninstaller that leaves no orphaned files/registry keys.

## FFmpeg / LGPL compliance

- We use `ffmpeg-sidecar` (a separate process), NOT a statically linked FFmpeg.
- FFmpeg builds we ship may include LGPL components:
  - Keep FFmpeg as a **dynamic** sidecar binary (no `--enable-static` linking of LGPL parts into our exe).
  - Ship the corresponding FFmpeg **source offer / version pin** in the bundle.
  - Include the LGPL/GPL license text for the exact build shipped.
- Document the FFmpeg build configuration and where to obtain its sources.

## Update channel (opt-in)

- `tauri-plugin-updater` is **opt-in**; the app is fully offline-capable with no
  telemetry and no account. Update checks must be user-initiated or clearly disclosed.

## Build gate before release

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check && cargo audit && cargo machete
cargo tauri build   # in src-tauri, after generating icons: `cargo tauri icon`
```
