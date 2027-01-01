//! Per-user auto-start (Slice 5b): writes/removes the standard
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` entry so the daemon
//! starts minimized in the tray at sign-in. No administrator rights needed.

use std::path::Path;

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW,
    RegOpenKeyExW, RegSetValueExW,
};
use windows::core::PCWSTR;

pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const VALUE_NAME: &str = "Leapa";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Command line stored in the Run value: the quoted executable path.
pub fn run_value_data(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

/// Create/update the HKCU Run entry to launch `exe` at sign-in.
pub fn set_autostart(exe: &Path) -> Result<(), String> {
    let subkey = wide(RUN_KEY);
    let mut hkey = HKEY::default();
    let r = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            None,
            windows::Win32::System::Registry::REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
    };
    if r != ERROR_SUCCESS {
        return Err(format!("RegCreateKeyExW failed ({})", r.0));
    }
    let data = run_value_data(exe);
    let data_wide = wide(&data);
    let bytes: Vec<u8> = data_wide.iter().flat_map(|u| u.to_le_bytes()).collect();
    let name = wide(VALUE_NAME);
    let res = unsafe {
        RegSetValueExW(
            hkey,
            PCWSTR(name.as_ptr()),
            None,
            REG_SZ,
            Some(bytes.as_slice()),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if res != ERROR_SUCCESS {
        return Err(format!("RegSetValueExW failed ({})", res.0));
    }
    Ok(())
}

/// Remove the HKCU Run entry (no-op when it is already absent).
pub fn clear_autostart() -> Result<(), String> {
    let subkey = wide(RUN_KEY);
    let mut hkey = HKEY::default();
    let r = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if r != ERROR_SUCCESS {
        // Key missing → nothing to remove.
        return Ok(());
    }
    let name = wide(VALUE_NAME);
    let res = unsafe { RegDeleteValueW(hkey, PCWSTR(name.as_ptr())) };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    // ERROR_FILE_NOT_FOUND (2) is fine too.
    if res != ERROR_SUCCESS && res.0 != 2 {
        return Err(format!("RegDeleteValueW failed ({})", res.0));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_value_is_a_quoted_exe_path() {
        let v = run_value_data(Path::new(r"D:\Program Files\Leapa\leapa-daemon.exe"));
        assert_eq!(v, "\"D:\\Program Files\\Leapa\\leapa-daemon.exe\"");
        assert!(v.starts_with('"') && v.ends_with('"'));
    }
}
