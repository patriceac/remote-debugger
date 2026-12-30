use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, GdiFlush, GetObjectType, HDC, OBJ_DC, OBJ_MEMDC, SRCCOPY,
};

/// Copy the requested region to the origin of a caller-owned bitmap, matching
/// Graphics.CopyFromScreen's default raster operation. No layered-window flag.
/// Returns 1 on success, 0 on GDI failure and -1 for invalid arguments.
///
/// # Safety
/// The caller must own both DCs for the duration of this synchronous call and
/// must not access their selected bitmaps concurrently.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_frame_gdi_copy(
    dst: HDC,
    src: HDC,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> i32 {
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

/// # Safety
/// Caller retains its authorized source DC. The result and its top-down
/// bitmap stay on the owner thread until the matching close.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_surface_create(
    src: HDC,
    width: i32,
    height: i32,
    bits: *mut *mut u32,
) -> *mut Surface {
    let Some(bits) = (unsafe { bits.as_mut() }) else {
        return null_mut();
    };
    *bits = null_mut();
    if src.is_null() {
        return null_mut();
    }
    let Some(surface) = Surface::new(src, width, height) else {
        return null_mut();
    };
    *bits = surface.pixels;
    Box::into_raw(Box::new(surface))
}
/// # Safety
/// The owner must hold an exclusive lease on its bitmap for this copy.
/// Clear every pixel before copying so a clipped region cannot leak a prior frame.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_surface_copy(
    surface: *mut Surface,
    src: HDC,
    x: i32,
    y: i32,
) -> i32 {
    let Some(s) = (unsafe { surface.as_mut() }) else {
        return 0;
    };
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
pub unsafe extern "system" fn rd_surface_close(surface: *mut Surface) {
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
        let mut pixels = null_mut();
        unsafe {
            let buffer = rd_surface_create(src.dc, 5, 3, &mut pixels);
            assert!(!buffer.is_null());
            pixels.write_bytes(255, 15);
            assert_eq!(rd_surface_copy(buffer, null_mut(), 0, 0), 0);
            assert_eq!(std::slice::from_raw_parts(pixels, 15), &[0; 15]);
            rd_surface_close(buffer);
            assert!(rd_surface_create(src.dc, 65536, 65536, &mut pixels).is_null());
        }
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
            assert_eq!(rd_frame_gdi_copy(dst.dc, src.dc, -3, -1, 3, 2), 1);
            assert_eq!(rd_frame_gdi_copy(dst.dc, src.dc, 0, 0, 0, 1), -1);
            assert_eq!(rd_frame_gdi_copy(dst.dc, src.dc, i32::MAX, 0, 1, 1), -1);
            assert_eq!(rd_frame_gdi_copy(dst.dc, null_mut(), 0, 0, 1, 1), -1);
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
