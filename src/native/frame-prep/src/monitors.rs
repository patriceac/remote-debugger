//! Read-only topology in EnumDisplayMonitors order, matching Screen.AllScreens.
use sha2::{Digest, Sha256};
use std::{
    ptr,
    sync::{LazyLock, Mutex},
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows_sys::Win32::{
    Foundation::RECT,
    Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
    },
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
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

// An ID is the SHA-256 of the existing compact monitor response, in display
// order. Cache both representations together, never the live enumeration.
#[derive(serde::Serialize)]
struct Description {
    index: usize,
    device: String,
    primary: bool,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

#[derive(Default)]
struct Snapshot {
    screens: Vec<Monitor>,
    description: Vec<u8>,
    hash: [u8; 32],
}

impl Snapshot {
    fn refresh(&mut self, layout: Layout) -> Option<Monitor> {
        let desktop = bounds(layout.union)?;
        if self.screens != layout.screens {
            let entries: Vec<_> = layout
                .screens
                .iter()
                .enumerate()
                .map(|(index, screen)| {
                    let name = &screen.device[..screen.device.iter().position(|&c| c == 0)?];
                    Some(Description {
                        index,
                        device: String::from_utf16(name).ok()?,
                        primary: screen.primary != 0,
                        x: screen.x,
                        y: screen.y,
                        width: screen.width,
                        height: screen.height,
                    })
                })
                .collect::<Option<_>>()?;
            let json = serde_json::to_vec(&entries).ok()?;
            self.hash = Sha256::digest(&json).into();
            self.description = json;
            self.screens = layout.screens;
        }
        Some(desktop)
    }

    fn target(&self, index: i32, desktop: Monitor) -> Option<Monitor> {
        if index == -1 {
            Some(desktop)
        } else {
            self.screens.get(usize::try_from(index).ok()?).copied()
        }
    }

    fn contains(&self, x: i32, y: i32) -> bool {
        self.screens.iter().any(|s| {
            (0..s.width).contains(&x.saturating_sub(s.x))
                && (0..s.height).contains(&y.saturating_sub(s.y))
        })
    }
}

fn snapshot<T>(read: impl FnOnce(&Snapshot, Monitor) -> T) -> Option<T> {
    static CACHE: LazyLock<Mutex<Snapshot>> = LazyLock::new(Mutex::default);
    let mut layout = Layout::default();
    let old = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if old.is_null() {
        return None;
    }
    let ok = unsafe {
        let result = EnumDisplayMonitors(
            ptr::null_mut(),
            ptr::null(),
            Some(visit),
            ptr::from_mut(&mut layout) as isize,
        );
        SetThreadDpiAwarenessContext(old);
        result
    };
    if ok == 0 || layout.failed || !layout.primary {
        return None;
    }
    let mut cache = CACHE.lock().ok()?;
    let desktop = cache.refresh(layout)?;
    Some(read(&cache, desktop))
}

/// # Safety
/// Caller lends separate writable storage for a monitor and the 32-byte ID.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_capture_target(
    index: i32,
    output: *mut Monitor,
    digest: *mut [u8; 32],
) -> i32 {
    if output.is_null() || digest.is_null() {
        return -1;
    }
    snapshot(|current, desktop| {
        let Some(screen) = current.target(index, desktop) else {
            return 0;
        };
        unsafe {
            output.write(screen);
            digest.write(current.hash);
        }
        1
    })
    .unwrap_or(-1)
}

/// Validate against the same snapshot used for the layout ID. The virtual
/// rectangle alone includes gaps between monitors.
/// # Safety
/// digest points to 32 writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_capture_point(x: i32, y: i32, digest: *mut [u8; 32]) -> i32 {
    if digest.is_null() {
        return -1;
    }
    snapshot(|current, _| {
        unsafe {
            digest.write(current.hash);
        }
        i32::from(current.contains(x, y))
    })
    .unwrap_or(-1)
}

/// # Safety
/// Output is writable for capacity bytes. A short buffer receives only the
/// required length as the return value.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_capture_monitors(output: *mut u8, capacity: usize) -> i32 {
    snapshot(|current, _| {
        let bytes = &current.description;
        if capacity >= bytes.len() && !output.is_null() {
            unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), output, bytes.len()) };
        }
        i32::try_from(bytes.len()).unwrap_or(-1)
    })
    .unwrap_or(-1)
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
        let mut current = Snapshot::default();
        let desktop = current.refresh(layout).unwrap();
        assert!(current.contains(-1600, -300) && current.contains(1919, 1079));
        assert!(!current.contains(-1, 600) && !current.contains(1920, 0));
        assert_eq!(current.target(-1, desktop).unwrap().width, 3520);
        assert_eq!(current.target(1, desktop).unwrap().device[0], 66);
        assert!(current.target(-2, desktop).is_none() && current.target(2, desktop).is_none());
        let wire = br#"[{"index":0,"device":"A","primary":false,"x":-1600,"y":-300,"width":1600,"height":900},{"index":1,"device":"B","primary":true,"x":0,"y":0,"width":1920,"height":1080}]"#;
        assert_eq!(current.description, wire);
        assert_eq!(current.hash, <[u8; 32]>::from(Sha256::digest(wire)));
    }
}
