//! A pool has one geometry. The host disposes all borrowed bitmap views
//! before closing it. Individual allocations never move or resize after use.
use std::{ptr, slice};

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Size {
    pub(super) width: i32,
    pub(super) height: i32,
}

impl Size {
    fn pixels(self) -> Option<usize> {
        if self.width <= 0 || self.height <= 0 {
            return None;
        }
        let count = self.width.checked_mul(self.height)?;
        count.checked_mul(4)?;
        Some(count as usize)
    }

    fn half(self, jpeg_width: i32) -> Option<Self> {
        ((320..=3840).contains(&jpeg_width) && self.width == 2 * jpeg_width && self.height % 2 == 0)
            .then_some(Self {
                width: jpeg_width,
                height: self.height / 2,
            })
    }
}

/// Preserve Math.Round's nearest-even behavior for both negotiated codecs.
#[unsafe(no_mangle)]
pub extern "system" fn rd_capture_dimensions(
    source: Size,
    max_width: i32,
    h264: i32,
    output: &mut Size,
) -> i32 {
    if source.pixels().is_none() || !matches!(h264, 0 | 1) {
        return 0;
    }
    let align = |n: i32| if h264 == 1 { (n & !1).max(2) } else { n };
    let width = align(if max_width <= 0 {
        source.width
    } else {
        source.width.min(max_width.clamp(320, 3840))
    });
    let height =
        align((source.height as f64 * width as f64 / source.width as f64).round_ties_even() as i32);
    *output = Size { width, height };
    i32::from(output.pixels().is_some())
}

pub struct Pool {
    pub(super) full: Size,
    half: Option<Size>,
    // A stream compares either full or preview frames, never both.
    current: usize,
    frames: [Vec<u32>; 3],
    layout: Vec<u16>,
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_capture_create(full: Size, jpeg_width: i32) -> *mut Pool {
    if full.pixels().is_none() {
        return ptr::null_mut();
    }
    Box::into_raw(Box::new(Pool {
        full,
        half: full.half(jpeg_width),
        current: 0,
        frames: Default::default(),
        layout: Vec::new(),
    }))
}

/// # Safety
/// The host lends the pool exclusively. Each returned pixel pointer is valid
/// until close. Only the current view may be written, never the baseline.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_capture_view(
    pool: &mut Pool,
    preview: i32,
    size: &mut Size,
    pixels: &mut *mut u32,
) -> i32 {
    *pixels = ptr::null_mut();
    let (slot, bounds) = match (preview, pool.half) {
        (0, Some(_)) => (2, pool.full),
        (0, None) => (pool.current, pool.full),
        (1, Some(half)) => (pool.current, half),
        (1, None) => return -1,
        _ => return -2,
    };
    let plane = &mut pool.frames[slot];
    if plane.is_empty() {
        let Some(count) = bounds.pixels() else {
            return -2;
        };
        if plane.try_reserve_exact(count).is_err() {
            return -2;
        }
        plane.resize(count, 0);
    }
    *size = bounds;
    *pixels = plane.as_mut_ptr();
    slot as i32
}

/// # Safety
/// The caller has finished writing this view and supplies a valid layout
/// identifier. Advance by rotating indices rather than copying the desktop.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_capture_track(
    pool: &mut Pool,
    slot: i32,
    name: *const u16,
    len: i32,
) -> i32 {
    if slot != pool.current as i32
        || name.is_null()
        || !(1..=256).contains(&len)
        || pool.frames[pool.current].is_empty()
    {
        return -1;
    }
    let layout = unsafe { slice::from_raw_parts(name, len as usize) };
    let changed = pool.layout != layout || pool.frames[0] != pool.frames[1];
    if pool.layout != layout {
        pool.layout.clear();
        pool.layout.extend_from_slice(layout);
    }
    pool.current ^= 1;
    i32::from(changed)
}

/// A separate pool per sender tracks the last encoded desktop. The baseline
/// never needs a GDI+ view and never aliases a rotating capture surface.
///
/// # Safety
/// The caller supplies locked BGRA rows, a pinned layout id and four writable
/// bounds, all distinct from the exclusive baseline pool and from one another.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_capture_region(
    pool: &mut Pool,
    source: *const u8,
    stride: i32,
    name: *const u16,
    len: i32,
    bounds: *mut [i32; 4],
) -> i32 {
    if name.is_null() || !(1..=256).contains(&len) || pool.half.is_some() {
        return -1;
    }
    let mut size = pool.full;
    let mut pixels = ptr::null_mut();
    if unsafe { rd_capture_view(pool, 0, &mut size, &mut pixels) } != 0 {
        return -1;
    }
    let layout = unsafe { slice::from_raw_parts(name, len as usize) };
    let compare = pool.layout == layout;
    let result = unsafe {
        crate::rd_frame_jpeg_region(
            source,
            stride,
            size.width,
            size.height,
            pixels.cast(),
            size.width * size.height,
            i32::from(compare),
            bounds,
        )
    };
    if result < 0 || !compare {
        pool.layout.clear();
        if result >= 0 {
            pool.layout.extend_from_slice(layout);
        }
    }
    result
}

/// # Safety
/// The caller disposes all views first and returns each owned pool once.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_capture_close(pool: *mut Pool) {
    if !pool.is_null() {
        unsafe { drop(Box::from_raw(pool)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_baseline_does_not_cross_layouts_or_failed_copies() {
        let mut frame = [0u32; 64 * 32];
        let mut bounds = [0; 4];
        let mut pool = unsafe {
            Box::from_raw(rd_capture_create(
                Size {
                    width: 64,
                    height: 32,
                },
                0,
            ))
        };
        let mut update = |frame: &[u32], id: u16, pitch| unsafe {
            rd_capture_region(&mut pool, frame.as_ptr().cast(), pitch, &id, 1, &mut bounds)
        };
        assert_eq!(update(&frame, 1, 256), 0);
        assert_eq!(update(&frame, 1, 256), 1);
        frame[12] = 8;
        assert_eq!(update(&frame, 1, 256), 2);
        assert_eq!(update(&frame, 2, 256), 0);
        assert_eq!(update(&frame, 2, 4), -1);
        assert_eq!(update(&frame, 2, 256), 0);
    }

    #[test]
    fn exact_pixel_and_layout_changes_rotate_without_reallocation() {
        for preview in [0, 1] {
            let mut size = Size {
                width: 640,
                height: 98,
            };
            let mut bits = ptr::null_mut();
            unsafe {
                let mut pool = Box::from_raw(rd_capture_create(size, preview * 320));
                let mut first = ptr::null_mut();
                for (i, (color, layout, expected)) in
                    [(0, 1u16, 1), (0, 1, 0), (1, 1, 1), (1, 1, 0), (1, 2, 1)]
                        .into_iter()
                        .enumerate()
                {
                    let slot = rd_capture_view(&mut pool, preview, &mut size, &mut bits);
                    assert_eq!(size.width, if preview == 1 { 320 } else { 640 });
                    assert_eq!(slot, (i & 1) as i32);
                    if i == 0 {
                        first = bits;
                    }
                    assert_eq!(bits == first, i % 2 == 0);
                    *bits.add(size.pixels().unwrap() - 1) = color;
                    assert_eq!(rd_capture_track(&mut pool, slot, &layout, 1), expected);
                    assert_eq!(rd_capture_track(&mut pool, slot, &layout, 1), -1);
                }
            }
        }
    }

    #[test]
    fn rejects_overflow_and_preserves_even_rounding() {
        let mut output = Size {
            width: 0,
            height: 0,
        };
        assert!(
            rd_capture_create(
                Size {
                    width: 65536,
                    height: 65536
                },
                0
            )
            .is_null()
        );
        let source = Size {
            width: 640,
            height: 481,
        };
        assert_eq!(source.half(320), None);
        assert_eq!(rd_capture_dimensions(source, 320, 0, &mut output), 1);
        assert_eq!(output.height, 240);
        assert_eq!(rd_capture_dimensions(source, 323, 1, &mut output), 1);
        assert_eq!(
            output,
            Size {
                width: 322,
                height: 242
            }
        );
    }
}
