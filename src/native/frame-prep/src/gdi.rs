use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, GdiFlush, GetDC, GetObjectType, HDC, OBJ_DC, OBJ_MEMDC, ReleaseDC, SRCCOPY,
};

/// Copy the requested region to the origin of a caller-owned bitmap, matching
/// Graphics.CopyFromScreen's default raster operation. No layered-window flag.
/// Returns 1 on success, 0 on GDI failure and -1 for invalid arguments.
///
/// # Safety
/// The caller must own both DCs for the duration of this synchronous call and
/// must not access their selected bitmaps concurrently.
unsafe fn copy_dc(dst: HDC, src: HDC, x: i32, y: i32, width: i32, height: i32) -> i32 {
    if dst.is_null()
        || src.is_null()
        || dst == src
        || width <= 0
        || height <= 0
        || x.checked_add(width).is_none()
        || y.checked_add(height).is_none()
        || unsafe { GetObjectType(dst) } as i32 != OBJ_MEMDC
        || !matches!(unsafe { GetObjectType(src) } as i32, OBJ_DC | OBJ_MEMDC)
    {
        return -1;
    }
    // Virtual-screen origins can be negative. The caller selected the monitor
    // and set thread DPI awareness before lending us its DCs.
    unsafe {
        i32::from(BitBlt(dst, 0, 0, width, height, src, x, y, SRCCOPY) != 0 && GdiFlush() != 0)
    }
}

use std::ptr::null_mut;
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, HBITMAP, SelectObject,
};

pub struct Surface {
    width: i32,
    height: i32,
    dc: HDC,
    bitmap: HBITMAP,
    previous: HBITMAP,
    pixels: *mut u32,
}

impl Surface {
    fn new(source: HDC, width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        width.checked_mul(height)?.checked_mul(4)?;
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(source);
            if dc.is_null() {
                return None;
            }
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                DeleteDC(dc);
                return None;
            }
            let previous = SelectObject(dc, bitmap);
            if previous.is_null() || previous as isize == -1 {
                DeleteObject(bitmap);
                DeleteDC(dc);
                return None;
            }
            Some(Self {
                width,
                height,
                dc,
                bitmap,
                previous,
                pixels: bits.cast(),
            })
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

// A persistent surface owns its screen DC for the lifetime of the bound
// capture thread. An ordinary frame borrows a DC for exactly one copy.
struct Screen(HDC);
impl Screen {
    fn open() -> Option<Self> {
        let dc = unsafe { GetDC(null_mut()) };
        if dc.is_null() { None } else { Some(Self(dc)) }
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        unsafe {
            ReleaseDC(null_mut(), self.0);
        }
    }
}

/// # Safety
/// Caller lends the selected target DC on the authorized capture thread.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_capture_gdi(
    dst: HDC,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> i32 {
    let Some(screen) = Screen::open() else {
        return 0;
    };
    unsafe { copy_dc(dst, screen.0, x, y, width, height) }
}

pub struct DesktopSurface(Surface, Screen);

/// # Safety
/// The output pointer is writable. Close the returned surface on its creating
/// thread once all borrowed views of its pixels have been disposed.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_surface_open(
    width: i32,
    height: i32,
    bits: *mut *mut u32,
) -> *mut DesktopSurface {
    let Some(bits) = (unsafe { bits.as_mut() }) else {
        return null_mut();
    };
    *bits = null_mut();
    let Some(screen) = Screen::open() else {
        return null_mut();
    };
    let Some(surface) = Surface::new(screen.0, width, height) else {
        return null_mut();
    };
    *bits = surface.pixels;
    Box::into_raw(Box::new(DesktopSurface(surface, screen)))
}

/// # Safety
/// The caller owns the live surface on its creating thread.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_surface_read(surface: *mut DesktopSurface, x: i32, y: i32) -> i32 {
    let Some(s) = (unsafe { surface.as_mut() }) else {
        return 0;
    };
    unsafe { copy_surface(&mut s.0, s.1.0, x, y) }
}

/// # Safety
/// The owner must hold an exclusive lease on its bitmap for this copy.
/// Clear every pixel before copying so a clipped region cannot leak a prior frame.
unsafe fn copy_surface(s: &mut Surface, src: HDC, x: i32, y: i32) -> i32 {
    unsafe {
        s.pixels.write_bytes(0, (s.width * s.height) as usize);
        i32::from(
            !src.is_null()
                && x.checked_add(s.width).is_some()
                && y.checked_add(s.height).is_some()
                && BitBlt(
                    s.dc,
                    0,
                    0,
                    s.width,
                    s.height,
                    src,
                    x,
                    y,
                    SRCCOPY | windows_sys::Win32::Graphics::Gdi::CAPTUREBLT,
                ) != 0
                && GdiFlush() != 0,
        )
    }
}
/// # Safety
/// Close once on the creating thread after releasing all borrowed views.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_surface_close(surface: *mut DesktopSurface) {
    if !surface.is_null() {
        unsafe {
            drop(Box::from_raw(surface));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Graphics::Gdi::SetViewportOrgEx;

    #[test]
    fn discarded_surface_has_no_pixels_from_an_earlier_copy() {
        let src = Surface::new(null_mut(), 5, 3).unwrap();
        let mut buffer = Surface::new(src.dc, 5, 3).unwrap();
        unsafe {
            buffer.pixels.write_bytes(255, 15);
            assert_eq!(copy_surface(&mut buffer, null_mut(), 0, 0), 0);
            assert_eq!(std::slice::from_raw_parts(buffer.pixels, 15), &[0; 15]);
        }
        assert!(Surface::new(src.dc, 65536, 65536).is_none());
    }

    #[test]
    fn copy_obeys_negative_monitor_origin_and_preserves_surrounding_pixels() {
        // Only two in-memory top-down DIBs. No screen/window DC is opened.
        let src = Surface::new(null_mut(), 5, 3).unwrap();
        let dst = Surface::new(null_mut(), 5, 3).unwrap();
        unsafe {
            for i in 0..15 {
                *src.pixels.add(i) = 0xff12_3400 + i as u32;
                *dst.pixels.add(i) = 0xabab_abab;
            }
            assert_ne!(SetViewportOrgEx(src.dc, 4, 2, null_mut()), 0);
            assert_eq!(copy_dc(dst.dc, src.dc, -3, -1, 3, 2), 1);
            assert_eq!(copy_dc(dst.dc, src.dc, 0, 0, 0, 1), -1);
            assert_eq!(copy_dc(dst.dc, src.dc, i32::MAX, 0, 1, 1), -1);
            assert_eq!(copy_dc(dst.dc, null_mut(), 0, 0, 1, 1), -1);
            for i in 0..15 {
                let expected = if i < 10 && i % 5 < 3 {
                    0xff12_3406 + i as u32
                } else {
                    0xabab_abab
                };
                assert_eq!(*dst.pixels.add(i), expected);
            }
        }
    }
}
