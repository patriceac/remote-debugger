mod application;
#[cfg(target_arch = "x86_64")]
mod avx2;
mod deployment;
pub use application::windows_main;
mod admin_setup;
mod capture;
mod cli;
mod cli_platform;
mod cli_remote;
mod cli_stream;
mod clipboard;
mod cursor;
mod desktop_install;
mod desktop_state;
mod diagnostics;
mod dxgi;
mod encoder;
mod explorer;
mod firewall;
mod gdi;
mod gpu;
mod host_instance;
mod host_launch;
mod identity;
mod input;
mod mobile_identity;
mod monitors;
mod peer_discovery;
mod protected_setup;
mod sharing;
mod startup;
mod ui_job;
use rd_support_service::wts;
mod pacing;
mod receiver;
mod region;
mod resources;
mod service_control;
mod stream;
#[cfg(test)]
mod tests;
mod tls;
mod transport;
mod update_client;
mod user_package;
mod user_software;
mod wgc;

use std::{ptr, slice};

struct Rows {
    first: *const u8,
    stride: isize,
    bytes: usize,
    height: usize,
    low: usize,
    end: usize,
}

impl Rows {
    fn new(first: *const u8, stride: i32, width: i32, height: i32) -> Option<Self> {
        let bytes = usize::try_from(width).ok()?.checked_mul(4)?;
        let height = usize::try_from(height).ok()?;
        let pitch = stride.checked_abs()? as usize;
        if first.is_null() || bytes == 0 || bytes > pitch || height == 0 {
            return None;
        }
        let last = pitch.checked_mul(height - 1)?;
        let span = last.checked_add(bytes)?;
        let low = if stride < 0 {
            first.addr().checked_sub(last)?
        } else {
            first.addr()
        };
        if low == 0 || span > isize::MAX as usize {
            return None;
        }
        Some(Self {
            first,
            stride: stride as isize,
            bytes,
            height,
            low,
            end: low.checked_add(span)?,
        })
    }

    fn at(&self, y: usize) -> *const u8 {
        self.first.wrapping_offset(y as isize * self.stride)
    }

    // SAFETY: the caller holds the entire source valid and immutable. Never
    // construct a byte slice spanning caller padding or write-only output.
    unsafe fn row(&self, y: usize) -> &[u8] {
        unsafe { slice::from_raw_parts(self.at(y), self.bytes) }
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.low < other.end && other.low < self.end
    }

    fn packed(&self) -> bool {
        self.bytes == self.stride.unsigned_abs()
    }

    fn lowest_row(&self) -> *const u8 {
        self.at(if self.stride < 0 { self.height - 1 } else { 0 })
    }
}

fn equal(a: &[u8], b: &[u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    if a.len() >= 128 && is_x86_feature_detected!("avx2") {
        return unsafe { avx2::equal(a, b) };
    }
    a == b
}

/// # Safety
/// Source rows must be readable and destination rows writable for width * 4
/// bytes. The two locked buffers must be distinct.
unsafe fn rd_frame_copy(
    source: *const u8,
    source_stride: i32,
    dest: *mut u8,
    dest_stride: i32,
    width: i32,
    height: i32,
) -> i32 {
    let (Some(a), Some(b)) = (
        Rows::new(source, source_stride, width, height),
        Rows::new(dest, dest_stride, width, height),
    ) else {
        return -1;
    };
    if a.overlaps(&b) {
        return -1;
    }
    unsafe {
        if a.packed() && a.stride == b.stride {
            ptr::copy_nonoverlapping(a.lowest_row(), b.lowest_row().cast_mut(), a.end - a.low);
        } else {
            for y in 0..a.height {
                ptr::copy_nonoverlapping(a.at(y), b.at(y).cast_mut(), a.bytes);
            }
        }
    }
    1
}

/// # Safety
/// Width and height describe the destination. Source dimensions must be
/// exactly twice both values. Buffers must remain locked, readable/writable
/// respectively, and disjoint for this call.
unsafe fn rd_frame_copy_half(
    source: *const u8,
    source_stride: i32,
    dest: *mut u8,
    dest_stride: i32,
    width: i32,
    height: i32,
) -> i32 {
    let (Some(w), Some(h)) = (width.checked_mul(2), height.checked_mul(2)) else {
        return -1;
    };
    let (Some(a), Some(b)) = (
        Rows::new(source, source_stride, w, h),
        Rows::new(dest, dest_stride, width, height),
    ) else {
        return -1;
    };
    if a.overlaps(&b) {
        return -1;
    }
    #[cfg(target_arch = "x86_64")]
    let vectorized = is_x86_feature_detected!("avx2");
    for y in 0..b.height {
        // The layout checks guarantee two full input rows for each output row.
        unsafe {
            let top = a.row(2 * y);
            let bottom = a.row(2 * y + 1);
            let out = b.at(y).cast_mut();
            #[cfg(target_arch = "x86_64")]
            let processed = if vectorized {
                avx2::half(top, bottom, out)
            } else {
                0
            };
            #[cfg(not(target_arch = "x86_64"))]
            let processed = 0;
            half_tail(
                &top[processed..],
                &bottom[processed..],
                out.add(processed / 2),
            );
        }
    }
    1
}

unsafe fn half_tail(top: &[u8], bottom: &[u8], out: *mut u8) {
    let pairs = top.as_chunks::<8>().0.iter().zip(bottom.as_chunks::<8>().0);
    for (x, (a, b)) in pairs.enumerate() {
        let mut pixel = [255; 4];
        for c in 0..3 {
            let sum = a[c] as u16 + a[c + 4] as u16 + b[c] as u16 + b[c + 4] as u16;
            pixel[c] = ((sum + 2) >> 2) as u8;
        }
        unsafe { out.add(4 * x).cast::<[u8; 4]>().write(pixel) }
    }
}

fn any(bytes: &[u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    let bytes = if is_x86_feature_detected!("avx2") {
        // SAFETY: feature-tested here. The kernel reads only full blocks.
        if unsafe { avx2::any(bytes) } {
            return true;
        }
        &bytes[bytes.len() & !31..]
    } else {
        bytes
    };
    bytes.iter().any(|&b| b != 0)
}

/// # Safety
/// All rows must contain width * 4 initialized bytes. DXGI considers an
/// empty frame to be zero in every byte, including alpha.
unsafe fn frame_empty(p: *const u8, stride: i32, width: i32, height: i32) -> i32 {
    let Some(rows) = Rows::new(p, stride, width, height) else {
        return -1;
    };
    let found = unsafe {
        if rows.packed() {
            any(slice::from_raw_parts(
                rows.lowest_row(),
                rows.end - rows.low,
            ))
        } else {
            (0..rows.height).any(|y| any(rows.row(y)))
        }
    };
    i32::from(!found)
}
