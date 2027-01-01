//! Windows system-tray icon + context menu (Slice 3c, `Shell_NotifyIconW`).
//!
//! The icon is the Leapa brand tile + white mark rendered by `overlay-win32`
//! (`render_brand_icon_rgba`) and converted to an `HICON` via
//! `CreateIconIndirect`. Right-click opens the menu:
//! Open App · Save Clip · Drop Bookmark · Toggle Replay · Toggle Mic ·
//! Open Clips Folder · Quit. Clicks are forwarded as [`TrayCommand`]s through a
//! channel to the daemon loop; double-click on the icon = Open App.

use std::ffi::c_void;
use std::path::Path;
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};

use overlay_win32::BrandIconImage;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFY_ICON_DATA_FLAGS,
    NOTIFYICONDATAW, Shell_NotifyIconW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, GetCursorPos, HICON, HWND_MESSAGE, ICONINFO, MF_SEPARATOR,
    MF_STRING, PostMessageW, RegisterClassExW, SW_SHOWNORMAL, SetForegroundWindow, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenuEx, WM_APP, WM_CONTEXTMENU, WM_LBUTTONDBLCLK, WM_NULL,
    WM_RBUTTONUP, WNDCLASS_STYLES, WNDCLASSEXW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

/// Tray menu / icon actions delivered to the daemon loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    OpenApp,
    SaveClip,
    DropBookmark,
    ToggleReplay,
    ToggleMic,
    OpenClipsFolder,
    Quit,
}

const TRAY_UID: u32 = 1;
const TRAY_CALLBACK_MSG: u32 = WM_APP + 1;
const CLASS_NAME: &str = "LeapaTrayHost";
const MENU_OPEN: usize = 101;
const MENU_SAVE: usize = 102;
const MENU_BOOKMARK: usize = 103;
const MENU_REPLAY: usize = 104;
const MENU_MIC: usize = 105;
const MENU_FOLDER: usize = 106;
const MENU_QUIT: usize = 107;

/// Channel to the daemon loop. The tray wndproc is a plain `extern "system"`
/// function, so it reads the sender from this process-wide slot.
static TRAY_TX: OnceLock<Mutex<Option<Sender<TrayCommand>>>> = OnceLock::new();

fn tray_tx() -> &'static Mutex<Option<Sender<TrayCommand>>> {
    TRAY_TX.get_or_init(|| Mutex::new(None))
}

fn send(cmd: TrayCommand) {
    if let Ok(guard) = tray_tx().lock()
        && let Some(tx) = guard.as_ref()
    {
        let _ = tx.send(cmd);
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == TRAY_CALLBACK_MSG {
        let ev = (lparam.0 as u32) & 0xFFFF;
        match ev {
            WM_RBUTTONUP | WM_CONTEXTMENU => {
                show_menu(hwnd);
            }
            WM_LBUTTONDBLCLK => send(TrayCommand::OpenApp),
            _ => {}
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Show the right-click menu at the cursor and forward the chosen action.
fn show_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let sep = PCWSTR::null();
        let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN, w!("Open App"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, sep);
        let _ = AppendMenuW(menu, MF_STRING, MENU_SAVE, w!("Save Clip"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_BOOKMARK, w!("Drop Bookmark"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_REPLAY, w!("Toggle Replay"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_MIC, w!("Toggle Mic"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, sep);
        let _ = AppendMenuW(menu, MF_STRING, MENU_FOLDER, w!("Open Clips Folder"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, sep);
        let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("Quit"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Required so the menu closes when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let flags: u32 = TPM_RIGHTBUTTON.0 | TPM_RETURNCMD.0;
        let chosen = TrackPopupMenuEx(menu, flags, pt.x, pt.y, hwnd, None).0 as usize;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        let cmd = match chosen {
            MENU_OPEN => Some(TrayCommand::OpenApp),
            MENU_SAVE => Some(TrayCommand::SaveClip),
            MENU_BOOKMARK => Some(TrayCommand::DropBookmark),
            MENU_REPLAY => Some(TrayCommand::ToggleReplay),
            MENU_MIC => Some(TrayCommand::ToggleMic),
            MENU_FOLDER => Some(TrayCommand::OpenClipsFolder),
            MENU_QUIT => Some(TrayCommand::Quit),
            _ => None,
        };
        if let Some(c) = cmd {
            send(c);
        }
    }
}

fn notify_data(
    hwnd: HWND,
    hicon: HICON,
    tip: &str,
    flags: NOTIFY_ICON_DATA_FLAGS,
) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        uFlags: flags,
        uCallbackMessage: TRAY_CALLBACK_MSG,
        hIcon: hicon,
        ..Default::default()
    };
    let units: Vec<u16> = tip.encode_utf16().take(127).collect();
    nid.szTip[..units.len()].copy_from_slice(&units);
    nid
}

/// Build an `HICON` from the straight-alpha RGBA brand image (32-bpp colour
/// bitmap + 1-bpp AND mask via `CreateIconIndirect`).
fn hicon_from_image(img: &BrandIconImage) -> Result<HICON, String> {
    let expected = (img.width as usize) * (img.height as usize) * 4;
    if img.rgba.len() != expected || img.width == 0 || img.height == 0 {
        return Err("invalid icon image".into());
    }
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return Err("CreateCompatibleDC failed".into());
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: img.width as i32,
                biHeight: -(img.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            bmiColors: [Default::default(); 1],
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let color: HBITMAP =
            match CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) => b,
                Err(e) => {
                    let _ = DeleteDC(dc);
                    return Err(format!("CreateDIBSection: {e}"));
                }
            };
        if bits.is_null() {
            let _ = DeleteObject(HGDIOBJ(color.0));
            let _ = DeleteDC(dc);
            return Err("CreateDIBSection returned null bits".into());
        }
        // Straight RGBA -> BGRA DIB (Windows icons use straight 32-bit alpha).
        let n = (img.width as usize) * (img.height as usize);
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, n * 4);
        for i in 0..n {
            dst[i * 4] = img.rgba[i * 4 + 2];
            dst[i * 4 + 1] = img.rgba[i * 4 + 1];
            dst[i * 4 + 2] = img.rgba[i * 4];
            dst[i * 4 + 3] = img.rgba[i * 4 + 3];
        }
        let mask: HBITMAP = CreateBitmap(img.width as i32, img.height as i32, 1, 1, None);
        let info = ICONINFO {
            fIcon: windows::core::BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&info).map_err(|e| format!("CreateIconIndirect: {e}"));
        let _ = DeleteObject(HGDIOBJ(mask.0));
        let _ = DeleteObject(HGDIOBJ(color.0));
        let _ = DeleteDC(dc);
        icon
    }
}

fn ensure_class() -> Result<windows::Win32::Foundation::HINSTANCE, String> {
    static CLASS: OnceLock<Result<isize, String>> = OnceLock::new();
    let res = CLASS.get_or_init(|| unsafe {
        let module = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
        let hinstance = windows::Win32::Foundation::HINSTANCE(module.0);
        let class_w = wide(CLASS_NAME);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: WNDCLASS_STYLES(0),
            lpfnWndProc: Some(tray_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            lpszClassName: PCWSTR(class_w.as_ptr()),
            ..Default::default()
        };
        // Keep the class name buffer alive for the process lifetime by leaking it.
        std::mem::forget(class_w);
        let atom = RegisterClassExW(&wc);
        if atom == 0 {
            Err(format!(
                "RegisterClassExW failed: {}",
                windows::core::Error::from_thread().message()
            ))
        } else {
            Ok(hinstance.0 as isize)
        }
    });
    match res {
        Ok(v) => Ok(windows::Win32::Foundation::HINSTANCE(*v as *mut c_void)),
        Err(e) => Err(e.clone()),
    }
}

/// Installed tray icon (removed on drop).
pub struct TrayIcon {
    hwnd: HWND,
    hicon: HICON,
}

impl TrayIcon {
    /// Create the hidden tray message window, convert `icon` to an `HICON` and
    /// register the notification icon with `Shell_NotifyIconW(NIM_ADD)`.
    pub fn install(
        icon: &BrandIconImage,
        tooltip: &str,
        tx: Sender<TrayCommand>,
    ) -> Result<Self, String> {
        {
            let slot = tray_tx();
            let mut guard = slot
                .lock()
                .map_err(|_| "tray sender poisoned".to_string())?;
            *guard = Some(tx);
        }
        let hinstance = ensure_class()?;
        let class_w = wide(CLASS_NAME);
        let title_w = wide("Leapa tray");
        let hwnd = unsafe {
            CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0),
                PCWSTR(class_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                WS_POPUP,
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinstance),
                None,
            )
        }
        .map_err(|e| format!("CreateWindowExW(tray): {e}"))?;
        let hicon = match hicon_from_image(icon) {
            Ok(h) => h,
            Err(e) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return Err(e);
            }
        };
        let nid = notify_data(hwnd, hicon, tooltip, NIF_MESSAGE | NIF_ICON | NIF_TIP);
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
        if !ok {
            unsafe {
                let _ = DestroyIcon(hicon);
                let _ = DestroyWindow(hwnd);
            }
            return Err("Shell_NotifyIconW(NIM_ADD) failed".into());
        }
        Ok(Self { hwnd, hicon })
    }

    /// Update the hover tooltip (`NIM_MODIFY`).
    pub fn set_tooltip(&self, tip: &str) -> bool {
        let nid = notify_data(self.hwnd, self.hicon, tip, NIF_TIP);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() }
    }

    /// Raw `HWND` of the hidden tray message window.
    pub fn hwnd_raw(&self) -> isize {
        self.hwnd.0 as isize
    }

    /// Raw `HICON` handle value.
    pub fn hicon_raw(&self) -> isize {
        self.hicon.0 as isize
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        let nid = notify_data(self.hwnd, self.hicon, "", NIF_MESSAGE | NIF_ICON | NIF_TIP);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            let _ = DestroyIcon(self.hicon);
            let _ = DestroyWindow(self.hwnd);
        }
        if let Ok(mut guard) = tray_tx().lock() {
            *guard = None;
        }
    }
}

/// Open a folder in Explorer (used by the "Open Clips Folder" tray item and
/// the "Open App" placeholder). Returns true when the shell accepted it.
pub fn open_folder(path: &Path) -> bool {
    let target = wide(&path.to_string_lossy());
    let verb = w!("open");
    let result = unsafe {
        ShellExecuteW(
            None,
            verb,
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    result.0 as usize > 32
}

/// Open Explorer with `path` selected (`explorer.exe /select,"path"`).
pub fn open_folder_select(path: &Path) -> bool {
    let exe = wide("explorer.exe");
    let params = wide(&format!("/select,\"{}\"", path.display()));
    let verb = w!("open");
    let result = unsafe {
        ShellExecuteW(
            None,
            verb,
            PCWSTR(exe.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    result.0 as usize > 32
}
