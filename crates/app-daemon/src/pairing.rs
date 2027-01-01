//! App/daemon pairing (Slice 5b): tray "Open App" focuses an existing Tauri
//! window or launches the shell executable next to the daemon.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowTextW, SW_RESTORE, SetForegroundWindow, ShowWindow,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Candidate shell executables: installer sibling first, then the cargo dev
/// workspace layout (`crates`/`src-tauri` under the same repo root).
pub fn app_exe_candidates(daemon_exe: &Path) -> Vec<PathBuf> {
    let dir = daemon_exe.parent().unwrap_or_else(|| Path::new("."));
    let mut v = Vec::new();
    if let Some(p) = std::env::var_os("LEAPA_APP_EXE") {
        v.push(PathBuf::from(p));
    }
    v.push(dir.join("Leapa.exe"));
    v.push(dir.join("leapa-shell.exe"));
    v.push(dir.join(r"..\..\src-tauri\target\release\leapa-shell.exe"));
    v.push(dir.join(r"..\..\src-tauri\target\debug\leapa-shell.exe"));
    v
}

struct Search {
    found: Option<HWND>,
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
    let search = unsafe { &mut *(lparam.0 as *mut Search) };
    let mut cls = [0u16; 64];
    let mut title = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut cls) };
    let t = unsafe { GetWindowTextW(hwnd, &mut title) };
    let cls_s = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
    let title_s = String::from_utf16_lossy(&title[..t.max(0) as usize]);
    if cls_s == "Tauri Window" && title_s == "Leapa" {
        search.found = Some(hwnd);
        return windows::core::BOOL(0);
    }
    windows::core::BOOL(1)
}

/// Focus the running Leapa window if there is one, otherwise spawn it.
/// Returns a short status string for the daemon log.
pub fn focus_or_launch_app() -> String {
    unsafe {
        let mut search = Search { found: None };
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut search as *mut Search as isize));
        if let Some(h) = search.found {
            let _ = ShowWindow(h, SW_RESTORE);
            let _ = SetForegroundWindow(h);
            return "focused existing window".into();
        }
    }
    let Ok(exe) = std::env::current_exe() else {
        return "cannot resolve daemon exe path".into();
    };
    for c in app_exe_candidates(&exe) {
        if c.is_file() {
            return match std::process::Command::new(&c)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
            {
                Ok(_) => format!("launched {}", c.display()),
                Err(e) => format!("failed to launch {}: {e}", c.display()),
            };
        }
    }
    "Leapa.exe not found next to the daemon".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_sibling_is_the_first_candidate_without_env_override() {
        let c = app_exe_candidates(Path::new(r"C:\Apps\Leapa\leapa-daemon.exe"));
        assert_eq!(c[0], PathBuf::from(r"C:\Apps\Leapa\Leapa.exe"));
        assert!(c.iter().any(|p| p.ends_with("leapa-shell.exe")));
    }
}
