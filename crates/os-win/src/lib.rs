//! # os-win
//! Thin, testable wrappers over Win32 that the rest of the engine relies on:
//! OS build detection, multi-monitor enumeration (with the **owning GPU adapter
//! LUID**), foreground/game detection, and `RegisterHotKey` with conflict
//! detection. All calls are out-of-process and non-injecting (see
//! `docs/ANTI_CHEAT_POLICY.md`).

use core_types::MonitorId;
use serde::{Deserialize, Serialize};
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_DESC1, IDXGIFactory1, IDXGIOutput,
};
use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey,
};
use windows::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
};
use windows::core::PCWSTR;

/// Minimum supported Windows 10 build. Below this we refuse to run.
pub const MIN_SUPPORTED_BUILD: u32 = 19041;
/// Builds in this range are Windows 10: WGC cannot hide its capture border, so
/// `capture-engine` must default to DXGI.
pub const WIN10_BUILD_RANGE: (u32, u32) = (19041, 20347);

#[derive(Debug, thiserror::Error)]
pub enum OsError {
    #[error("Windows build {0} is below the minimum supported build {MIN_SUPPORTED_BUILD}")]
    Unsupported(u32),
    #[error("windows api failed: {0}")]
    Win32(String),
}

/// Detected Windows environment used to pick sane capture defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowsInfo {
    pub major: u32,
    pub build: u32,
    pub is_win11: bool,
    /// True when WGC cannot hide its yellow capture border (Win10).
    pub wgc_border_unhideable: bool,
}

impl WindowsInfo {
    /// Read the real OS version via `RtlGetVersion` (unaffected by the
    /// compatibility-flags shim that lies to `GetVersionEx`). Refuses < 19041.
    pub fn detect() -> Result<Self, OsError> {
        unsafe {
            let mut info = OSVERSIONINFOW {
                dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
                ..Default::default()
            };
            if RtlGetVersion(&mut info).is_err() {
                return Err(OsError::Win32("RtlGetVersion failed".into()));
            }
            let build = info.dwBuildNumber;
            if build < MIN_SUPPORTED_BUILD {
                return Err(OsError::Unsupported(build));
            }
            Ok(Self {
                major: info.dwMajorVersion,
                build,
                is_win11: build >= 22000,
                wgc_border_unhideable: build >= WIN10_BUILD_RANGE.0 && build <= WIN10_BUILD_RANGE.1,
            })
        }
    }
}

/// GPU vendor of a DXGI adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    /// Microsoft Basic Render Driver and other software adapters — skip for capture.
    Software,
    Other(u32),
}

impl GpuVendor {
    pub fn from_id(id: u32) -> Self {
        match id {
            0x10DE => GpuVendor::Nvidia,
            0x1002 => GpuVendor::Amd,
            0x8086 => GpuVendor::Intel,
            0x1414 => GpuVendor::Software,
            other => GpuVendor::Other(other),
        }
    }
}

/// A DXGI (LUID) adapter identity used to bind capture to the owning GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AdapterLuid {
    pub high: i32,
    pub low: u32,
}

/// One physical monitor, its desktop bounds, refresh rate and owning adapter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub id: MonitorId,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub refresh_hz: u32,
    pub owning_adapter: AdapterLuid,
    pub vendor: GpuVendor,
    pub is_primary: bool,
    pub device_name: String,
    /// Index of this output **within its owning adapter** (`EnumOutputs` index).
    /// Required to bind a DXGI duplication to the correct output on multi-monitor
    /// adapters; `id` is the global enumeration index and is NOT this value.
    pub output_index: u32,
}

impl MonitorInfo {
    pub fn width(&self) -> u32 {
        (self.right - self.left).max(0) as u32
    }
    pub fn height(&self) -> u32 {
        (self.bottom - self.top).max(0) as u32
    }
}

/// Enumerate every attached monitor and resolve the GPU adapter that owns it.
/// This owning-LUID binding is what prevents the dual-GPU 4–6 FPS collapse.
pub fn enumerate_monitors() -> Result<Vec<MonitorInfo>, OsError> {
    unsafe {
        let factory: IDXGIFactory1 =
            CreateDXGIFactory1().map_err(|e| OsError::Win32(format!("CreateDXGIFactory1: {e}")))?;
        let mut out = Vec::new();
        let mut id = 0u32;
        let mut adapter_index = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_index) {
            let desc: DXGI_ADAPTER_DESC1 = adapter.GetDesc1().unwrap_or_default();
            let luid = AdapterLuid {
                high: desc.AdapterLuid.HighPart,
                low: desc.AdapterLuid.LowPart,
            };
            let vendor = GpuVendor::from_id(desc.VendorId);
            let mut output_index = 0u32;
            while let Ok(output) = adapter.EnumOutputs(output_index) {
                if let Some(m) = monitor_from_output(&output, luid, vendor, id, output_index) {
                    out.push(m);
                    id += 1;
                }
                output_index += 1;
            }
            adapter_index += 1;
        }
        Ok(out)
    }
}

unsafe fn monitor_from_output(
    output: &IDXGIOutput,
    luid: AdapterLuid,
    vendor: GpuVendor,
    id: u32,
    output_index: u32,
) -> Option<MonitorInfo> {
    unsafe {
        let d = output.GetDesc().ok()?;
        if !d.AttachedToDesktop.as_bool() {
            return None;
        }
        let device_name = utf16_array_to_string(&d.DeviceName);
        let refresh = current_refresh_hz(&d.DeviceName);
        let rect = d.DesktopCoordinates;
        Some(MonitorInfo {
            id: MonitorId(id),
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
            refresh_hz: refresh,
            owning_adapter: luid,
            vendor,
            is_primary: rect.left == 0 && rect.top == 0,
            device_name,
            output_index,
        })
    }
}

unsafe fn current_refresh_hz(device: &[u16; 32]) -> u32 {
    unsafe {
        let mut mode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        // Pass the device name as a wide string; EnumDisplaySettingsW fills the mode.
        if EnumDisplaySettingsW(PCWSTR(device.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode).as_bool()
        {
            mode.dmDisplayFrequency
        } else {
            0
        }
    }
}

fn utf16_array_to_string(a: &[u16]) -> String {
    let end = a.iter().position(|&c| c == 0).unwrap_or(a.len());
    String::from_utf16_lossy(&a[..end])
}

/// A candidate foreground game window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForegroundGame {
    pub process_name: String,
    pub window_title: String,
    pub monitor: MonitorId,
    pub is_fullscreen: bool,
}

/// Heuristic game detector: `SHQueryUserNotificationState` + foreground rect
/// covering a monitor + user allowlist/blacklist. Honors the two independent
/// capture toggles.
#[derive(Debug, Clone)]
pub struct GameDetector {
    pub allowlist: Vec<String>,
    pub blacklist: Vec<String>,
    pub desktop_capture_enabled: bool,
    pub game_capture_enabled: bool,
}

impl Default for GameDetector {
    fn default() -> Self {
        Self {
            allowlist: Vec::new(),
            blacklist: Vec::new(),
            desktop_capture_enabled: true,
            game_capture_enabled: true,
        }
    }
}

impl GameDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Case-insensitive, `.exe`-insensitive membership test (pure, tested now).
    fn matches(list: &[String], name: &str) -> bool {
        let n = name.to_ascii_lowercase();
        let n = n.strip_suffix(".exe").unwrap_or(&n);
        list.iter().any(|a| {
            let a = a.to_ascii_lowercase();
            a.strip_suffix(".exe").unwrap_or(&a) == n
        })
    }

    /// Detect the foreground window and classify it against the lists.
    pub fn detect(&self, monitors: &[MonitorInfo]) -> Result<Option<ForegroundGame>, OsError> {
        unsafe {
            let fg = GetForegroundWindow();
            if fg.is_invalid() {
                return Ok(None);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            let process_name = process_name_for_pid(pid)?;
            let is_blacklisted = Self::matches(&self.blacklist, &process_name);
            let in_allowlist =
                self.allowlist.is_empty() || Self::matches(&self.allowlist, &process_name);

            // Fullscreen: D3D exclusive OR (busy + window covers a monitor).
            let quns = SHQueryUserNotificationState().map(|s| s.0).unwrap_or(0);
            let mut rect = windows::Win32::Foundation::RECT::default();
            GetWindowRect(fg, &mut rect).map_err(|e| OsError::Win32(e.to_string()))?;
            let covering = monitors.iter().find(|m| {
                rect.left <= m.left
                    && rect.top <= m.top
                    && rect.right >= m.right
                    && rect.bottom >= m.bottom
            });
            let is_fullscreen = quns == QUNS_RUNNING_D3D_FULL_SCREEN.0
                || (covering.is_some() && (quns == 2 /*QUNS_BUSY*/ || quns == 3));

            // Toggle gating.
            if is_fullscreen && !self.game_capture_enabled {
                return Ok(None);
            }
            if !is_fullscreen && !self.desktop_capture_enabled {
                return Ok(None);
            }
            if is_blacklisted || !in_allowlist {
                return Ok(None);
            }

            let title = window_title(fg);
            Ok(Some(ForegroundGame {
                process_name,
                window_title: title,
                monitor: covering.map(|m| m.id).unwrap_or(MonitorId(0)),
                is_fullscreen,
            }))
        }
    }
}

unsafe fn window_title(hwnd: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 256];
        let n = GetWindowTextW(hwnd, &mut buf);
        if n <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

unsafe fn process_name_for_pid(pid: u32) -> Result<String, OsError> {
    if pid == 0 {
        return Ok(String::new());
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            .map_err(|e| OsError::Win32(format!("OpenProcess: {e}")))?;
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        let res = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut size,
        );
        let _ = CloseHandle(handle);
        match res {
            Ok(()) => {
                let full = String::from_utf16_lossy(&buf[..size as usize]);
                let name = full.rsplit(['\\', '/']).next().unwrap_or(&full).to_string();
                Ok(name)
            }
            Err(e) => Err(OsError::Win32(format!("QueryFullProcessImageName: {e}"))),
        }
    }
}

/// A parsed global hotkey.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    pub modifiers: u32,
    pub vk: u32,
}

impl Hotkey {
    /// Parse a combo like `"ctrl+alt+shift+f10"`. Pure logic, implemented now.
    pub fn parse(combo: &str) -> Option<Hotkey> {
        let mut modifiers = 0u32;
        let mut vk = 0u32;
        for tok in combo.split('+').map(str::trim).filter(|t| !t.is_empty()) {
            match tok.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => modifiers |= MOD_CONTROL.0,
                "alt" => modifiers |= MOD_ALT.0,
                "shift" => modifiers |= MOD_SHIFT.0,
                "win" | "super" | "meta" => modifiers |= MOD_WIN.0,
                "norepeat" => modifiers |= MOD_NOREPEAT.0,
                other => vk = virtual_key(other)?,
            }
        }
        (vk != 0).then_some(Hotkey { modifiers, vk })
    }
}

/// Map a token to a Win32 virtual-key code (subset sufficient for hotkeys).
fn virtual_key(tok: &str) -> Option<u32> {
    let t = tok.to_ascii_uppercase();
    let b = t.as_bytes();
    if t.len() == 1 && b[0].is_ascii_alphanumeric() {
        return Some(b[0] as u32); // VK for 0-9 and A-Z equal their ASCII codes.
    }
    if let Some(n) = t.strip_prefix('F')
        && let Ok(f) = n.parse::<u32>()
        && (1..=24).contains(&f)
    {
        return Some(0x70 + f - 1); // VK_F1 == 0x70
    }
    match t.as_str() {
        "SPACE" => Some(0x20),
        "ENTER" | "RETURN" => Some(0x0D),
        "ESC" | "ESCAPE" => Some(0x1B),
        "TAB" => Some(0x09),
        _ => None,
    }
}

/// Typed result of a hotkey registration attempt.
#[derive(Debug, thiserror::Error)]
pub enum HotkeyError {
    #[error("invalid combo: {0}")]
    InvalidCombo(String),
    #[error("hotkey already registered: {0}")]
    Conflict(String),
    #[error("RegisterHotKey failed: {0}")]
    Win32(String),
}

/// Register a global hotkey via `RegisterHotKey` (never a low-level hook).
/// A combo taken by another app returns [`HotkeyError::Conflict`].
pub fn register_hotkey(hwnd: Option<HWND>, id: i32, combo: &str) -> Result<(), HotkeyError> {
    let hk = Hotkey::parse(combo).ok_or_else(|| HotkeyError::InvalidCombo(combo.into()))?;
    unsafe {
        RegisterHotKey(hwnd, id, HOT_KEY_MODIFIERS(hk.modifiers), hk.vk).map_err(|e| {
            // ERROR_HOTKEY_ALREADY_REGISTERED == 1409 -> 0x80070581.
            if e.code() == windows::core::HRESULT(0x8007_0581u32 as i32) {
                HotkeyError::Conflict(combo.into())
            } else {
                HotkeyError::Win32(e.to_string())
            }
        })
    }
}

/// Unregister a previously registered hotkey id.
pub fn unregister_hotkey(hwnd: Option<HWND>, id: i32) {
    unsafe {
        let _ = UnregisterHotKey(hwnd, id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_combo() {
        let hk = Hotkey::parse("ctrl+alt+f10").unwrap();
        assert_eq!(hk.modifiers, MOD_CONTROL.0 | MOD_ALT.0);
        assert_eq!(hk.vk, 0x79); // VK_F10 = 0x70 + 9
    }

    #[test]
    fn rejects_unknown_key() {
        assert!(Hotkey::parse("ctrl+bogus").is_none());
    }

    #[test]
    fn vendor_mapping() {
        assert_eq!(GpuVendor::from_id(0x1002), GpuVendor::Amd);
        assert_eq!(GpuVendor::from_id(0x1414), GpuVendor::Software);
    }

    #[test]
    fn allowlist_matches_ignoring_ext() {
        assert!(GameDetector::matches(&["Valorant.exe".into()], "valorant"));
        assert!(!GameDetector::matches(&["valorant".into()], "chrome"));
    }

    // Manual, hardware-dependent verification (not in CI): run with
    //   cargo test -p os-win -- --ignored --nocapture
    #[test]
    #[ignore]
    fn print_real_machine_state() {
        let os = WindowsInfo::detect().unwrap();
        println!("OS: {os:?}");
        for m in enumerate_monitors().unwrap() {
            println!("Monitor: {m:?}");
        }
        let d = GameDetector::new();
        println!(
            "Foreground: {:?}",
            d.detect(&enumerate_monitors().unwrap()).unwrap()
        );
    }
}
