//! A transparent, non-activating DirectComposition overlay on the assisted PC.
use crate::cursor;
use std::ptr::{null, null_mut};
use windows_sys::{
    Win32::{
        Foundation::{HWND, POINT, RECT},
        Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
    },
    core::w,
};

#[repr(C)]
struct Attribute {
    id: i32,
    data: *mut i32,
    size: usize,
}

// The attribute entry point is exported by user32 but absent from its SDK import library.
#[link(name = "user32.dll", kind = "raw-dylib", modifiers = "+verbatim")]
unsafe extern "system" {
    fn SetWindowCompositionAttribute(window: HWND, attr: *const Attribute) -> i32;
}

const WIDTH: i32 = 310;
const HEIGHT: i32 = 135;

fn bounds(screen: RECT, [x, y]: [i32; 2], local: Option<[i32; 2]>) -> [i32; 4] {
    let mut left = x.saturating_sub(28).clamp(
        screen.left,
        screen.right.saturating_sub(WIDTH).max(screen.left),
    );
    let mut top = y.saturating_sub(48).clamp(
        screen.top,
        screen.bottom.saturating_sub(HEIGHT).max(screen.top),
    );
    let mut right = left.saturating_add(WIDTH);
    let mut bottom = top.saturating_add(HEIGHT);
    if let Some([lx, ly]) = local {
        left = left.min(lx);
        top = top.min(ly);
        right = right.max(lx.saturating_add(40));
        bottom = bottom.max(ly.saturating_add(40));
    }
    [
        left,
        top,
        right.saturating_sub(left),
        bottom.saturating_sub(top),
    ]
}

#[derive(PartialEq)]
struct Layout {
    area: [i32; 4],
    local: Option<[i32; 2]>,
    dpi: u32,
}

pub(super) struct Overlay {
    window: HWND,
    pub(super) cursor: rd_video::Cursor,
    surface: Option<cursor::Cursor>,
    layout: Option<Layout>,
}

impl Overlay {
    pub(super) fn new() -> Result<Self, ()> {
        unsafe {
            let instance = GetModuleHandleW(null());
            let class = w!("RemoteDebugger.SharedPointer");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(DefWindowProcW),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 {
                return Err(());
            }
            let window = CreateWindowExW(
                WS_EX_NOACTIVATE
                    | WS_EX_NOREDIRECTIONBITMAP
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOOLWINDOW,
                class,
                null(),
                WS_POPUP,
                0,
                0,
                WIDTH,
                HEIGHT,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if window.is_null() {
                return Err(());
            }
            let overlay = Self {
                window,
                cursor: rd_video::Cursor::default(),
                surface: None,
                layout: None,
            };
            if SetLayeredWindowAttributes(window, 0, 255, LWA_ALPHA) == 0 {
                return Err(());
            }
            // Windows Graphics Capture and Desktop Duplication use different
            // exclusion flags. Preserve both, as on the original overlay.
            SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE);
            let mut exclude = 1;
            SetWindowCompositionAttribute(
                window,
                &Attribute {
                    id: 24,
                    data: &mut exclude,
                    size: size_of::<i32>(),
                },
            );
            Ok(overlay)
        }
    }

    pub(super) fn warm(&mut self) {
        if self.surface.is_none() {
            self.surface = cursor::create(windows::Win32::Foundation::HWND(self.window)).ok();
            if let Some(surface) = &mut self.surface {
                let _ = surface.present(
                    &vec![0; (WIDTH * HEIGHT * 4) as usize],
                    WIDTH as u32,
                    HEIGHT as u32,
                );
            }
        }
    }

    pub(super) fn hide(&mut self) {
        if self.layout.take().is_some() {
            unsafe {
                ShowWindow(self.window, SW_HIDE);
            }
        }
    }

    pub(super) fn draw(&mut self, [x, y]: [i32; 2], local: Option<[i32; 2]>) {
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            let handle = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
            if GetMonitorInfoW(handle, &mut monitor) == 0 {
                self.hide();
                return;
            }
        }
        let area = bounds(monitor.rcMonitor, [x, y], local);
        let mut layout = Layout {
            area,
            local,
            dpi: unsafe { GetDpiForWindow(self.window) },
        };
        if !self.cursor.visual_changed() && self.layout.as_ref() == Some(&layout) {
            return;
        }
        let [left, top, w, h] = area;
        // Move before painting to pick up the destination monitor DPI.
        if unsafe {
            SetWindowPos(
                self.window,
                HWND_TOPMOST,
                left,
                top,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            )
        } == 0
        {
            self.hide();
            return;
        }
        layout.dpi = unsafe { GetDpiForWindow(self.window) };
        let Ok(pixels) = self.cursor.overlay(area, layout.dpi, local) else {
            self.hide();
            return;
        };
        self.warm();
        if self
            .surface
            .as_mut()
            .is_none_or(|s| s.present(&pixels, w as u32, h as u32).is_err())
        {
            self.surface = None;
            self.hide();
            return;
        }
        if self.layout.is_none() {
            unsafe {
                ShowWindow(self.window, SW_SHOWNOACTIVATE);
            }
        }
        self.layout = Some(layout);
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.surface = None;
        unsafe {
            DestroyWindow(self.window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overlay_stays_on_monitor_until_drag_needs_a_second_pointer() {
        let screen = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        assert_eq!(bounds(screen, [-1, 1079], None), [-310, 945, 310, 135]);
        assert_eq!(
            bounds(screen, [-1920, 0], Some([120, 120])),
            [-1920, 0, 2080, 160]
        );
    }
}
