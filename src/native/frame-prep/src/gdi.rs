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

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null_mut;
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
        DeleteDC, DeleteObject, HBITMAP, SelectObject, SetViewportOrgEx,
    };

    struct Surface {
        dc: HDC,
        bitmap: HBITMAP,
        previous: HBITMAP,
        pixels: *mut u32,
    }

    impl Surface {
        fn new() -> Self {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: 5,
                    biHeight: -3,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            unsafe {
                let dc = CreateCompatibleDC(null_mut());
                assert!(!dc.is_null());
                let mut bits = null_mut();
                let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
                assert!(!bitmap.is_null() && !bits.is_null());
                let previous = SelectObject(dc, bitmap);
                assert!(!previous.is_null());
                Self {
                    dc,
                    bitmap,
                    previous,
                    pixels: bits.cast(),
                }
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

    #[test]
    fn copy_obeys_negative_monitor_origin_and_preserves_surrounding_pixels() {
        // Only two in-memory top-down DIBs. No screen/window DC is opened.
        let src = Surface::new();
        let dst = Surface::new();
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
