//! Native Windows capture sessions and synchronous BGRA transforms.
//! No caller-owned pointers or DCs are retained. Scan0 addresses
//! the first logical row even when the byte stride is negative.
//! The predicates return 1 for true, 0 for false.
//! Invalid layouts return -1 without touching the destination.

#[cfg(target_arch = "x86_64")]
mod avx2;
mod capture;
#[cfg(windows)]
mod catalog_sources;
#[cfg(windows)]
mod cli;
#[cfg(windows)]
mod cli_platform;
#[cfg(windows)]
mod cli_remote;
#[cfg(windows)]
mod cli_stream;
#[cfg(windows)]
mod host_instance;
#[cfg(windows)]
mod heartbeat;
#[cfg(windows)]
mod identity;
#[cfg(windows)]
mod mobile_identity;
#[cfg(windows)]
mod pairing;
#[cfg(windows)]
mod private_access;
#[cfg(windows)]
mod protected_setup;
#[cfg(windows)]
mod startup;
#[cfg(windows)]
mod clipboard;
#[cfg(windows)]
mod cursor;
mod desktop_install;
#[cfg(windows)]
mod diagnostics;
#[cfg(windows)]
mod dxgi;
mod encoder;
#[cfg(windows)]
mod explorer;
#[cfg(windows)]
mod file_drop;
#[cfg(windows)]
mod firewall;
mod fingerprint;
#[cfg(windows)]
mod gdi;
mod gpu;
mod handoff;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod install;
#[cfg(windows)]
mod installer;
mod jpeg;
#[cfg(windows)]
mod maintenance;
#[cfg(windows)]
mod maintenance_client;
#[cfg(windows)]
mod monitors;
#[cfg(windows)]
mod desktop_state;
#[cfg(windows)]
mod network;
#[cfg(windows)]
mod peer_discovery;
#[cfg(windows)]
mod power;
#[cfg(windows)]
mod restart_credential;
#[cfg(windows)]
#[path = "../../support-service/src/wts.rs"]
mod wts;
#[cfg(windows)]
mod service_control;
#[cfg(windows)]
mod routing;
#[cfg(windows)]
mod rpc;
#[cfg(windows)]
mod tls;
#[cfg(windows)]
mod transport;
mod pacing;
#[cfg(windows)]
#[path = "../../support-service/src/pipe_io.rs"]
mod pipe_io;
// The signed receiver payload is loaded by the network worker and desktop
// helpers. Keep its active session state independent of the capture engines.
mod receiver;
mod region;
#[cfg(windows)]
mod resources;
mod source;
mod stream;
mod transfer;
#[cfg(windows)]
mod update_client;
#[cfg(windows)]
#[path = "../../desktop-cli/src/user_context.rs"]
mod user_context;
#[cfg(windows)]
mod user_package;
#[cfg(windows)]
mod user_software;
mod viewer;
#[cfg(windows)]
mod wgc;
pub use region::rd_frame_jpeg_region;
#[cfg(test)]
mod tests;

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
/// Both locked inputs must have height readable rows of width * 4 initialized
/// bytes. Inputs may alias. Alpha participates, row padding does not.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_frame_same(
    a: *const u8,
    a_stride: i32,
    b: *const u8,
    b_stride: i32,
    width: i32,
    height: i32,
) -> i32 {
    let (Some(a), Some(b)) = (
        Rows::new(a, a_stride, width, height),
        Rows::new(b, b_stride, width, height),
    ) else {
        return -1;
    };
    // Both rows have the same byte count. Packed buffers in the same
    // orientation are one continuous span, including bottom-up pairs.
    unsafe {
        if a.packed() && a.stride == b.stride {
            let len = a.end - a.low;
            return equal(
                slice::from_raw_parts(a.lowest_row(), len),
                slice::from_raw_parts(b.lowest_row(), len),
            ) as i32;
        }
        (0..a.height).all(|y| equal(a.row(y), b.row(y))) as i32
    }
}

/// # Safety
/// Source rows must be readable and destination rows writable for width * 4
/// bytes. The two locked buffers must be distinct.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_frame_copy(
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
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_frame_copy_half(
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

fn any<const VISIBLE: bool>(bytes: &[u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    let bytes = if is_x86_feature_detected!("avx2") {
        // SAFETY: feature-tested here. The kernel reads only full blocks.
        if unsafe { avx2::any::<VISIBLE>(bytes) } {
            return true;
        }
        &bytes[bytes.len() & !31..]
    } else {
        bytes
    };
    if VISIBLE {
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[0] > 16 || p[1] > 16 || p[2] > 16)
    } else {
        bytes.iter().any(|&b| b != 0)
    }
}

/// Check a packed BGRA buffer for even one RGB channel above 16, ignoring
/// alpha. Incomplete pixels are rejected.
pub fn has_visible_pixels(bgra: &[u8]) -> Option<bool> {
    bgra.len().is_multiple_of(4).then(|| any::<true>(bgra))
}

unsafe fn scan<const VISIBLE: bool>(p: *const u8, stride: i32, width: i32, height: i32) -> i32 {
    let Some(rows) = Rows::new(p, stride, width, height) else {
        return -1;
    };
    let found = unsafe {
        if rows.packed() {
            any::<VISIBLE>(slice::from_raw_parts(
                rows.lowest_row(),
                rows.end - rows.low,
            ))
        } else {
            (0..rows.height).any(|y| any::<VISIBLE>(rows.row(y)))
        }
    };
    (found == VISIBLE) as i32
}

/// # Safety
/// The locked input must supply width * 4 initialized bytes on every row.
/// A visible pixel means any RGB byte greater than 16. Alpha is ignored.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_frame_visible(
    p: *const u8,
    stride: i32,
    width: i32,
    height: i32,
) -> i32 {
    unsafe { scan::<true>(p, stride, width, height) }
}

/// # Safety
/// The locked input must supply width * 4 initialized bytes on every row.
/// DXGI's empty-frame check requires zero in every byte, including alpha.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_frame_empty(
    p: *const u8,
    stride: i32,
    width: i32,
    height: i32,
) -> i32 {
    unsafe { scan::<false>(p, stride, width, height) }
}
