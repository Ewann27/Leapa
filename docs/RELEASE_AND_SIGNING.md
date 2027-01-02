# Release & Signing (Leapa v1.0)

Everything below is the checklist for cutting a signed Leapa v1.0 release on Windows.
Nothing here changes Leapa's runtime behaviour: the app stays fully out-of-process and
telemetry-free (see `ANTI_CHEAT_POLICY.md`).

## 1. Build artifacts

```powershell
# From the repo root (all caches/builds on D: to keep C: free)
$env:CARGO_HOME = 'D:\cargo'
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
npm --prefix ui install
npm --prefix ui run build

# Sidecar daemon: release build copied next to the shell for bundling
cargo build --release -p app-daemon --bin leapa-daemon
Copy-Item target\release\leapa-daemon.exe `
  src-tauri\binaries\leapa-daemon-x86_64-pc-windows-msvc.exe

# Installer (MSI + NSIS). Tauri CLI: `npm i -D @tauri-apps/cli` (no cargo-tauri needed)
$env:LOCALAPPDATA = 'D:\leapa-test\localappdata'   # keeps WiX/NSIS tool cache off C:
Push-Location src-tauri
..\ui\node_modules\.bin\tauri.cmd build
Pop-Location
```

Outputs (relative to `src-tauri\target\release\bundle\`):

| File | Purpose |
|------|---------|
| `nsis\Leapa_1.0.1_x64-setup.exe` | per-user installable NSIS setup (recommended) |
| `msi\Leapa_1.0.1_x64_en-US.msi` | MSI package (WiX) |
| `..\Leapa.exe` | Tauri shell (WebView2, React UI) |
| bundled `leapa-daemon.exe` | tray/capture daemon from `externalBin` (`src-tauri/binaries/leapa-daemon-x86_64-pc-windows-msvc.exe`) |

`src-tauri/binaries/` is git-ignored; produce it in the release pipeline. The installer
ships **both** executables so the single-app lifecycle works out of the box (tray
"Open App" launches/focuses `Leapa.exe`; starting `Leapa.exe` auto-starts
`leapa-daemon.exe` minimized in the tray when `\\.\pipe\leapa-daemon` is not up).

## 2. FFmpeg / LGPL compliance

- Leapa never links FFmpeg into its own binaries. It spawns a **separate `ffmpeg.exe`
  process** (`ffmpeg-sidecar 2.7.1`) **only during an explicit user export**. Capture
  and replay never touch FFmpeg.
- **Resolution order at export time** (`clip-processor::resolve_ffmpeg`):
  1. `LEAPA_FFMPEG` environment override
  2. a **bundled `ffmpeg.exe` next to `Leapa.exe`** (or `ffmpeg\ffmpeg.exe` /
     `ffmpeg\bin\ffmpeg.exe`) — the preferred LGPL distribution path
  3. `%…%\app.leapa.desktop\ffmpeg\ffmpeg.exe` cache downloaded on first export
  4. `ffmpeg.exe` on `PATH`
- **Auto-download**: the primary URL is the **BtbN LGPL** Windows x64 build
  (`https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-lgpl.zip`);
  the ffmpeg-sidecar/gyan.dev essentials URL is only a fallback. Downloaded archives are
  unpacked with ffmpeg-sidecar into the cache dir; progress is shown in the Export modal.
- **Bundling for offline installs (recommended)**: download the same BtbN
  `ffmpeg-master-latest-win64-lgpl.zip`, take `bin\ffmpeg.exe`, place it next to
  `Leapa.exe` (or add it to the installer under the app directory), and ship the files
  below in an `ffmpeg-licenses\` folder next to it:
  - the LGPLv3 text (`COPYING.LGPLv3`) from the archive,
  - the build's `README.txt` / exact version string (`ffmpeg.exe -version`),
  - a source offer: a written offer valid for 3 years plus the exact upstream source
    URL (BtbN FFmpeg-Builds release tag + FFmpeg commit printed by `-version`).
- **No libx264 in the LGPL build**: `clip-processor` probes `ffmpeg -encoders` at
  export time. With libx264 (e.g. a user-provided GPL ffmpeg) exports use exact 2-pass
  VBR; with the LGPL build they use hardware H.264 (`h264_amf` / `h264_nvenc` /
  `h264_qsv` / `h264_mf`, then `libopenh264`) under the target byte cap with automatic
  0.88× retries. If you deliberately ship a GPL ffmpeg containing libx264, label the
  installer GPL and include the GPLv3 text + source offer for that build as well.
- Never rename, patch or statically link FFmpeg objects into `Leapa.exe` or
  `leapa-daemon.exe`; keep it a plain separate executable so LGPL relinking obligations
  stay satisfied by replacement.
- Record for every release: FFmpeg build URL, version string, commit hash, license
  (LGPLv3), SHA-256 of the bundled/unpacked `ffmpeg.exe`.

## 3. Code signing — OV Authenticode certificate

Leapa's publisher entity should hold an **Organization Validated (OV) code-signing
certificate** (EV is optional; OV already establishes publisher reputation). Because
CA/Browser Forum rules now require private keys in FIPS 140-2 level 2 / CC EAL4+ hardware
(USB token or cloud HSM) for both OV and EV code signing, plan for a hardware token or
a cloud signing service.

**Choosing a CA for a worldwide publisher outside US/CA/EU/UK**: pick a CA that
issues OV code-signing certificates to legal entities **worldwide** and accepts
non-local registration documents (e.g. GlobalSign, SSL.com, Sectigo, Certum, DigiCert
international entities) — confirm in writing that your country is not on the CA's
exclusion list (US/CA/EU/UK-specific offers often exclude or price differently for the
rest of the world). Requirements are the same everywhere:

1. **Identity validation**: legal entity registration document (business registry
   extract with registration number), tax/VAT or equivalent, articles of association for
   the legal name/address, and a callback to a publicly listed phone number or a
   domain/WHOIS or email verification for the contact. Allow 1–5 business days.
2. **Key custody**: the CA ships a USB token (ExpressCard/USB) or enables a cloud HSM
   (Azure Trusted Signing, SSL.com eSigner, GlobalSign Atlas, DigiCert KeyLocker). The
   private key never leaves the token/HSM.
3. **Sign binaries** (SHA-256 + RFC 3161 timestamp so signatures survive expiry):

```powershell
signtool sign /fd sha256 /td sha256 /tr http://timestamp.digicert.com /a Leapa.exe
signtool sign /fd sha256 /td sha256 /tr http://timestamp.digicert.com /a leapa-daemon.exe
signtool sign /fd sha256 /td sha256 /tr http://timestamp.digicert.com /a Leapa_1.0.1_x64-setup.exe
signtool sign /fd sha256 /td sha256 /tr http://timestamp.digicert.com /a Leapa_1.0.1_x64_en-US.msi
signtool verify /pa /v Leapa_1.0.1_x64-setup.exe
```

   Tauri can sign during the bundle step via `bundle.windows.certificateThumbprint`,
   `digestAlgorithm: "sha256"`, `timestampUrl` (or pass `--config` overrides), or sign
   the artifacts afterwards with `signtool`. Sign the daemon sidecar **before** copying
   it into `src-tauri/binaries/` so the bundled copy is already signed.
4. **Reputation warm-up**: every new signer starts with zero SmartScreen reputation.
   Sign consistently with the same certificate, keep the version/company strings
   identical (`Leapa`, publisher legal name), and publish a stable download page.

## 4. Microsoft WDSI / SmartScreen false-positive checklist

Windows Defender / SmartScreen may flag unsigned or freshly-signed installers that
write to HKCU Run, create a tray icon, register global hotkeys, capture the screen and
spawn a child process (`ffmpeg.exe`) — all legitimate here, all explainable:

- [ ] All shipped PE files signed with a valid timestamped OV/EV signature
      (`signtool verify /pa /v` clean for `Leapa.exe`, `leapa-daemon.exe`,
      `Leapa_…-setup.exe`, `.msi`).
- [ ] Product/company/copyright VersionInfo present in both executables
      (file description, product name "Leapa", version 1.0.0.0, legal copyright).
- [ ] No packers/obfuscators; no UPX on Leapa executables.
- [ ] Same publisher name on binaries, installer and download page; stable domain with
      privacy policy + contact email; optional EV certificate shortens warm-up.
- [ ] Submit each release at the Microsoft Security Intelligence portal
      (https://www.microsoft.com/en-us/wdsi/filesubmission) as **Incorrectly detected**
      if flagged, or as a new software submission for reputation:
      - file type: installer (`.exe`/`.msi`) **and** the two inner executables,
      - origin: "Software developer", company name matching the certificate,
      - additional info: "Leapa — local instant-replay screen recorder. Out-of-process
        capture (DXGI Desktop Duplication / WGC, WASAPI loopback), layered Direct2D
        overlay, global hotkeys via RegisterHotKey, HKCU Run entry only when the user
        toggles 'Start minimized with Windows', optional ffmpeg.exe sidecar for user
        exports. No injection, no kernel driver, no telemetry.",
      - attach `docs/ANTI_CHEAT_POLICY.md` or a short PDF summary and the SHA-256 of
        each file.
- [ ] After any false positive is fixed, bump the file version (1.0.0 → 1.0.1) before
      resubmitting; re-check `Get-MpThreatDetection` on a clean Windows 11 VM with
      Defender cloud protection ON and OFF.
- [ ] Publish the SHA-256 checksums of the installers on the download page.

## 5. Win10 / Win11 QA test matrix (release gate)

| Area | Windows 10 22H2 (19045) — primary dev box | Windows 11 23H2/24H2 (clean VM) |
|------|-------------------------------------------|----------------------------------|
| Install | NSIS per-user install; no admin prompt; Start Menu + uninstall entry | same |
| MSI | install/uninstall leaves no files or Run/Startup leftovers | same |
| First run | `Leapa.exe` auto-starts `leapa-daemon.exe` minimized (tray icon only, 0 WebView2 at idle after close) | same |
| Tray pairing | "Open App" launches `Leapa.exe`, second click focuses the existing window | same |
| Close window | X exits shell → 0 `msedgewebview2.exe` children; daemon keeps recording; tray still present | same |
| Autostart | Settings → Start minimized with Windows ON → `HKCU\…\Run\Leapa` written; sign-out/in starts only the tray daemon; OFF removes the value | same |
| Capture | Live replay, Save clip (Ctrl+Alt+S), bookmark (Ctrl+Alt+B), mic toggle, quick panel (Ctrl+Alt+Q) | same |
| Audio | App tracks + mic, AAC 96/128/160/192 snapping | same |
| Overlay | Toast + picker + quick panel on FSO fullscreen game; note Exclusive Fullscreen caveat | same (WGC/DXGI both OK; DXGI default on 19045, verify WGC on 11) |
| Library/Editor | MF thumbnails, video preview via asset protocol, trim/crop/mixer, 21:9→16:9 | same |
| Export | Discord 20 MB cap respected (≤ 19 000 000 B, faststart, H.264+AAC decode clean), Original smart-trim/remux, cancel cleanup, Copy file to clipboard | same |
| FFmpeg | offline (no ffmpeg) → first export downloads LGPL build with progress; bundled `ffmpeg.exe` next to app is preferred when present | same, plus check Defender doesn't quarantine the downloaded binary |
| Crash recovery | kill daemon mid-recording → next start prunes orphan `temp\segments` + `temp\export` and starts clean | same |
| Shutdown | Ctrl+C / tray Quit finalizes the active segment, removes temp segments, exits ffmpeg children | same |
| GPU matrix | AMD RX 9060 XT (AMF) primary; spot-check NVIDIA (NVENC) and Intel (QSV) if available | same |
| Themes | All 4 themes switch live and persist | same |
| Anti-cheat | transparency card visible; no `SendInput`/injection imports in shipped binaries; check with Process Monitor that no game process is opened | same |

Run `D:\leapa-test\ui5a-probe.ps1` (export) and the lifecycle probe script on each row
that changed since the last build. Only sign a build that passed every row.

## 6. Update channel (opt-in)

- `tauri-plugin-updater` is **opt-in**; the app is fully offline-capable with no
  telemetry and no account. Update checks must be user-initiated or clearly disclosed.

## 7. Build gate before release

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check && cargo audit && cargo machete
npm --prefix ui run build
# installer: see section 1 (`tauri build` in src-tauri)
```
