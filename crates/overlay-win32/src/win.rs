//! Raw layered-window plumbing: class registration, DIB-backed surface,
//! `UpdateLayeredWindow`, monitor enumeration, DPI and click-through queries.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    EnumDisplayMonitors, GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO,
    SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_EXSTYLE, GetSystemMetrics,
    GetWindowLongPtrW, HWND_TOPMOST, RegisterClassExW, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos, ShowWindow, ULW_ALPHA, UpdateLayeredWindow,
    WINDOW_EX_STYLE, WNDCLASS_STYLES, WNDCLASSEXW, WS_POPUP,
};
use windows::core::BOOL;
use windows::core::{PCWSTR, w};

use crate::OverlayError;
use crate::layout::MonitorRect;

const CLASS_NAME: &str = "LeapaOverlayHud";
/// `MONITORINFOF_PRIMARY` (not exposed by `windows` 0.101 under that name).
const MONITORINFOF_PRIMARY: u32 = 1;

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn ensure_class() -> Result<HINSTANCE, OverlayError> {
    static CLASS: OnceLock<Result<isize, String>> = OnceLock::new();
    let res = CLASS.get_or_init(|| unsafe {
        let module: HMODULE = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let hinstance = HINSTANCE(module.0);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: WNDCLASS_STYLES(0),
            lpfnWndProc: Some(overlay_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: Default::default(),
            hCursor: Default::default(),
            hbrBackground: Default::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: w!("LeapaOverlayHud"),
            hIconSm: Default::default(),
        };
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
        Ok(v) => Ok(HINSTANCE(*v as *mut c_void)),
        Err(e) => Err(OverlayError::Win32(e.clone())),
    }
}

/// A layered (`WS_EX_LAYERED`) popup window backed by a 32-bit premultiplied
/// DIB section. Content is pushed with `UpdateLayeredWindow(..., ULW_ALPHA)`,
/// so per-pixel alpha is exact and there is no erase/repaint flicker.
pub(crate) struct LayeredSurface {
    hwnd: HWND,
    mem_dc: HDC,
    bitmap: Option<HBITMAP>,
    old_bitmap: Option<HGDIOBJ>,
    width: i32,
    height: i32,
}

impl LayeredSurface {
    pub(crate) fn new(ex_style: u32, title: &str) -> Result<Self, OverlayError> {
        let hinstance = ensure_class()?;
        let title_w = wide(title);
        let class_w = wide(CLASS_NAME);
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(ex_style),
                PCWSTR(class_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(hinstance),
                None,
            )
        }
        .map_err(|e| {
            OverlayError::Win32(format!("CreateWindowExW(style=0x{ex_style:08X}): {e}"))
        })?;
        let mem_dc = unsafe { CreateCompatibleDC(None) };
        if mem_dc.is_invalid() {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return Err(OverlayError::Win32("CreateCompatibleDC failed".into()));
        }
        Ok(Self {
            hwnd,
            mem_dc,
            bitmap: None,
            old_bitmap: None,
            width: 0,
            height: 0,
        })
    }

    pub(crate) fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub(crate) fn dc(&self) -> HDC {
        self.mem_dc
    }

    /// Ensure the DIB section (and the window's DC selection) matches `w`Ã—`h`.
    pub(crate) fn resize(&mut self, w: i32, h: i32) -> Result<(), OverlayError> {
        let w = w.max(1);
        let h = h.max(1);
        if self.bitmap.is_some() && self.width == w && self.height == h {
            return Ok(());
        }
        if let Some(prev) = self.bitmap.take() {
            if let Some(old) = self.old_bitmap.take() {
                unsafe {
                    SelectObject(self.mem_dc, old);
                }
            }
            unsafe {
                let _ = DeleteObject(HGDIOBJ(prev.0));
            }
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [Default::default(); 1],
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bitmap = unsafe {
            CreateDIBSection(Some(self.mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
        }
        .map_err(|e| OverlayError::Win32(format!("CreateDIBSection: {e}")))?;
        if bitmap.0.is_null() || bits.is_null() {
            return Err(OverlayError::Win32("CreateDIBSection returned null".into()));
        }
        let old = unsafe { SelectObject(self.mem_dc, HGDIOBJ(bitmap.0)) };
        self.old_bitmap = Some(old);
        self.bitmap = Some(bitmap);
        self.width = w;
        self.height = h;
        Ok(())
    }

    /// Push the DIB to the layered window at screen position `(x, y)` size
    /// `(w, h)` with per-pixel alpha.
    pub(crate) fn update(&mut self, x: i32, y: i32, w: i32, h: i32) -> Result<(), OverlayError> {
        self.resize(w, h)?;
        let dst = POINT { x, y };
        let size = SIZE { cx: w, cy: h };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&dst),
                Some(&size),
                Some(self.mem_dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        }
        .map_err(|e| OverlayError::Win32(format!("UpdateLayeredWindow: {e}")))
    }

    pub(crate) fn ex_style(&self) -> u32 {
        unsafe { GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32 }
    }

    pub(crate) fn set_ex_style(&self, style: u32) {
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, style as isize);
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }

    pub(crate) fn show_no_activate(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
    }

    pub(crate) fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    /// Place the (topmost) window at `(x, y)` size `(w, h)` without activating it.
    pub(crate) fn place_topmost(&self, x: i32, y: i32, w: i32, h: i32) {
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    /// True when the window at screen point `(x, y)` is NOT this overlay window
    /// (i.e. clicks at that point pass through to whatever is underneath).
    pub(crate) fn click_through_at(&self, x: i32, y: i32) -> bool {
        let hit =
            unsafe { windows::Win32::UI::WindowsAndMessaging::WindowFromPoint(POINT { x, y }) };
        hit != self.hwnd
    }
}

impl Drop for LayeredSurface {
    fn drop(&mut self) {
        unsafe {
            if let Some(b) = self.bitmap.take() {
                if let Some(old) = self.old_bitmap.take() {
                    SelectObject(self.mem_dc, old);
                }
                let _ = DeleteObject(HGDIOBJ(b.0));
            }
            let _ = DeleteDC(self.mem_dc);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// DPI scale factor of the primary display (`1.0` at 96 DPI).
pub(crate) fn dpi_scale() -> f32 {
    let dpi = unsafe { GetDpiForSystem() };
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
}

unsafe extern "system" fn enum_monitor_proc(
    monitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let out = unsafe { &mut *(lparam.0 as *mut Vec<MonitorRect>) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool() {
        out.push(MonitorRect {
            x: mi.rcMonitor.left,
            y: mi.rcMonitor.top,
            w: mi.rcMonitor.right - mi.rcMonitor.left,
            h: mi.rcMonitor.bottom - mi.rcMonitor.top,
            primary: (mi.dwFlags & MONITORINFOF_PRIMARY) != 0,
        });
    }
    BOOL(1)
}

/// All monitors in virtual-screen coordinates (primary first if Windows reports
/// it first; otherwise in enumeration order).
pub(crate) fn monitor_rects() -> Vec<MonitorRect> {
    let mut out: Vec<MonitorRect> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor_proc),
            LPARAM(&mut out as *mut Vec<MonitorRect> as isize),
        );
    }
    if out.is_empty() {
        let w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        if w > 0 && h > 0 {
            out.push(MonitorRect {
                x: 0,
                y: 0,
                w,
                h,
                primary: true,
            });
        }
    }
    out
}
