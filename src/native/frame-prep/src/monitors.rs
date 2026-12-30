//! Read-only topology in EnumDisplayMonitors order, matching Screen.AllScreens.
//! The caller sets per-monitor DPI awareness for enumeration and capture.
use std::ptr;
use windows_sys::Win32::{
    Foundation::RECT,
    Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
    },
};

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct Monitor {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    primary: i32,
    device: [u16; 32],
}

fn bounds(r: RECT) -> Option<Monitor> {
    let width = r.right.checked_sub(r.left)?;
    let height = r.bottom.checked_sub(r.top)?;
    (width > 0 && height > 0).then_some(Monitor {
        x: r.left,
        y: r.top,
        width,
        height,
        ..Default::default()
    })
}

#[derive(Default)]
struct Layout {
    screens: Vec<Monitor>,
    primary: bool,
    union: RECT,
    failed: bool,
}

impl Layout {
    fn add(&mut self, info: MONITORINFOEXW, rect: RECT) -> Option<()> {
        let r = info.monitorInfo.rcMonitor;
        if (rect.left, rect.top, rect.right, rect.bottom) != (r.left, r.top, r.right, r.bottom) {
            return None;
        }
        let mut screen = bounds(r)?;
        let length = info.szDevice.iter().position(|&v| v == 0)?;
        if length == 0 {
            return None;
        }
        screen.device[..length].copy_from_slice(&info.szDevice[..length]);
        screen.primary = (info.monitorInfo.dwFlags & 1) as i32; // MONITORINFOF_PRIMARY
        if (screen.primary != 0 && self.primary)
            || self.screens.iter().any(|m| m.device == screen.device)
        {
            return None;
        }
        self.primary |= screen.primary != 0;
        let u = &mut self.union;
        if self.screens.is_empty() {
            *u = r;
        } else {
            u.left = u.left.min(r.left);
            u.top = u.top.min(r.top);
            u.right = u.right.max(r.right);
            u.bottom = u.bottom.max(r.bottom);
        }
        self.screens.push(screen);
        Some(())
    }
}

unsafe extern "system" fn visit(monitor: HMONITOR, _: HDC, rect: *mut RECT, data: isize) -> i32 {
    let layout = unsafe { &mut *(data as *mut Layout) };
    let mut info = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            cbSize: size_of::<MONITORINFOEXW>() as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    if rect.is_null()
        || unsafe { GetMonitorInfoW(monitor, ptr::from_mut(&mut info).cast()) } == 0
        || layout.add(info, unsafe { *rect }).is_none()
    {
        layout.failed = true;
        return 0;
    }
    1
}

/// Returns the required record count, including virtual bounds at slot zero.
/// A failed or partial enumeration never writes a layout.
/// # Safety
/// The caller lends a writable array of `capacity` monitor records for this call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_frame_monitors(output: *mut Monitor, capacity: i32) -> i32 {
    if output.is_null() || capacity <= 0 {
        return -1;
    }
    let mut layout = Layout::default();
    let ok = unsafe {
        EnumDisplayMonitors(
            ptr::null_mut(),
            ptr::null(),
            Some(visit),
            ptr::from_mut(&mut layout) as isize,
        )
    };
    if ok == 0 || layout.failed || !layout.primary {
        return -1;
    }
    let Some(virtual_bounds) = bounds(layout.union) else {
        return -1;
    };
    let Ok(count) = i32::try_from(layout.screens.len() + 1) else {
        return -1;
    };
    if count <= capacity {
        unsafe {
            output.write(virtual_bounds);
            ptr::copy_nonoverlapping(layout.screens.as_ptr(), output.add(1), layout.screens.len());
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_and_negative_origins_survive_and_mixed_snapshots_fail() {
        assert_eq!(size_of::<Monitor>(), 84);
        let mut layout = Layout::default();
        let mut info = MONITORINFOEXW::default();
        info.szDevice[0] = 65;
        let left = RECT {
            left: -1600,
            top: -300,
            right: 0,
            bottom: 600,
        };
        info.monitorInfo.rcMonitor = left;
        layout.add(info, left).unwrap();
        assert!(layout.add(info, left).is_none());
        info.szDevice[0] = 66;
        info.monitorInfo.dwFlags = 1;
        let main = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        info.monitorInfo.rcMonitor = main;
        assert!(layout.add(info, left).is_none());
        layout.add(info, main).unwrap();
        assert_eq!(layout.screens[0].x, -1600);
        assert_eq!(layout.screens[1].primary, 1);
        let v = bounds(layout.union).unwrap();
        assert_eq!((v.x, v.y, v.width, v.height), (-1600, -300, 3520, 1380));
    }
}
