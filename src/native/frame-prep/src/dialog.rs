//! Win32 dialogs start empty. Controls are sized after the monitor DPI is known.
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    Graphics::{
        Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
        Gdi::{
            CreateRoundRectRgn, DeleteObject, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST,
            MONITORINFO, MonitorFromWindow, SetWindowRgn,
        },
    },
    System::Threading::GetCurrentThreadId,
    UI::WindowsAndMessaging::{DLGTEMPLATE, GetWindowThreadProcessId},
};

pub(crate) fn on_current_thread(hwnd: HWND) -> bool {
    !hwnd.is_null()
        && unsafe { GetWindowThreadProcessId(hwnd, std::ptr::null_mut()) == GetCurrentThreadId() }
}

#[repr(C, align(4))]
pub(crate) struct Template {
    pub header: DLGTEMPLATE,
    menu_class_title: [u16; 3],
}

impl Template {
    pub fn new(style: u32, ex: u32) -> Self {
        Self {
            header: DLGTEMPLATE {
                style,
                dwExtendedStyle: ex,
                ..Default::default()
            },
            menu_class_title: [0; 3],
        }
    }
}

pub(crate) fn work_area(owner: HWND) -> Option<RECT> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        (GetMonitorInfoW(
            MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST),
            &mut info,
        ) != 0)
            .then_some(info.rcWork)
    }
}

pub(crate) fn dark_caption(hwnd: HWND, enabled: bool) {
    let dark = i32::from(enabled);
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&raw const dark).cast(),
            4,
        );
    }
}

pub(crate) fn round_window(hwnd: HWND, width: i32, height: i32, diameter: i32) {
    unsafe {
        let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, diameter, diameter);
        if !region.is_null() && SetWindowRgn(hwnd, region, 1) == 0 {
            DeleteObject(region);
        }
    }
}
