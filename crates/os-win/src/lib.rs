//! # os-win
//! Thin, testable wrappers over Win32 that the rest of the engine relies on:
//! OS build detection, foreground/game detection, `RegisterHotKey`, and
//! multi-monitor enumeration. The actual FFI is implemented in vertical slices;
//! this scaffold defines the surface and the pure logic that is testable now.

use core_types::MonitorId;
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum OsError {
    #[error("not implemented yet: {0}")]
    NotImplemented(&'static str),
    #[error("windows api failed: {0}")]
    Win32(String),
}

/// Detected Windows environment used to pick sane defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowsInfo {
    pub build: u32,
    pub is_win11: bool,
}

impl WindowsInfo {
    /// Read the OS build number. Slice: call `RtlGetVersion` / `ntdll`.
    pub fn detect() -> Result<Self, OsError> {
        Err(OsError::NotImplemented("RtlGetVersion"))
    }
}

/// A candidate foreground game window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForegroundGame {
    pub process_name: String,
    pub window_title: String,
    pub monitor: MonitorId,
    /// True when `SHQueryUserNotificationState` reports a fullscreen app is focused.
    pub is_fullscreen: bool,
}

/// Heuristic game detector: foreground rect check + fullscreen query + exe allowlist.
#[derive(Debug, Default, Clone)]
pub struct GameDetector {
    /// Lowercased executable names explicitly allowlisted by the user.
    pub allowlist: Vec<String>,
}

impl GameDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cheap, non-OS heuristic usable now: is this exe on the allowlist?
    /// Compares case-insensitively and ignores a trailing `.exe`.
    pub fn is_allowlisted(&self, process_name: &str) -> bool {
        let p = process_name.to_ascii_lowercase();
        let p = p.strip_suffix(".exe").unwrap_or(&p);
        self.allowlist.iter().any(|a| {
            let a = a.to_ascii_lowercase();
            a.strip_suffix(".exe").unwrap_or(&a) == p
        })
    }

    /// Slice: `GetForegroundWindow` + `SHQueryUserNotificationState` + rect→monitor.
    pub fn detect(&self) -> Result<Option<ForegroundGame>, OsError> {
        Err(OsError::NotImplemented("GetForegroundWindow"))
    }
}

/// A registered global hotkey (via `RegisterHotKey`, never a low-level hook).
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
                "ctrl" | "control" => modifiers |= MOD_CONTROL,
                "alt" => modifiers |= MOD_ALT,
                "shift" => modifiers |= MOD_SHIFT,
                "win" | "super" | "meta" => modifiers |= MOD_WIN,
                other => vk = virtual_key(other)?,
            }
        }
        (vk != 0).then_some(Hotkey { modifiers, vk })
    }
}

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const MOD_NOREPEAT: u32 = 0x4000;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_combo() {
        let hk = Hotkey::parse("ctrl+alt+f10").unwrap();
        assert_eq!(hk.modifiers, MOD_CONTROL | MOD_ALT);
        assert_eq!(hk.vk, 0x79); // VK_F10 = 0x70 + 9
    }

    #[test]
    fn rejects_unknown_key() {
        assert!(Hotkey::parse("ctrl+bogus").is_none());
    }

    #[test]
    fn allowlist_is_case_insensitive() {
        let d = GameDetector {
            allowlist: vec!["Valorant.exe".into()],
        };
        assert!(d.is_allowlisted("valorant"));
        assert!(!d.is_allowlisted("chrome"));
    }
}
