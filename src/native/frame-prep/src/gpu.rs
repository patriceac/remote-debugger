//! One synchronous transaction on the caller's existing DXGI/WGC session.
//! The caller owns the typed COM interfaces. We borrow only mapped byte rows.
use crate::{Rows, rd_frame_copy, rd_frame_copy_half, rd_frame_empty};

// Keep in sync with NativeFrames.GpuOp. Only Acquire returns 0 (timeout)
// or 2 (DXGI mouse-only update). All other successful operations return 1.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(i32)]
enum Op {
    Acquire = 1,
    Map = 2,
    Lock = 3,
    Unlock = 4,
    Unmap = 5,
    Release = 6,
}

#[derive(Default)]
struct Plane {
    data: *mut u8,
    pitch: i32,
}

type Step = unsafe extern "system" fn(i32, u32, *mut *mut u8, *mut i32) -> i32;

/// Returns 1 for a copied image, 0 to keep the current version and -1 on
/// failure. Only successful image copies advance the caller's frame version.
///
/// # Safety
/// The synchronous callback must not unwind. Map and Lock lend disjoint, valid
/// BGRA rows until Unmap and Unlock respectively. Lock exposes the destination
/// at half width and height when requested. Neither pointer escapes this call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_frame_gpu_read(
    step: Option<Step>,
    width: i32,
    height: i32,
    wgc: i32,
    has_frame: i32,
    half: i32,
    wait_ms: u32,
) -> i32 {
    let Some(step) = step else { return -1 };
    if ![wgc, has_frame, half].iter().all(|v| matches!(v, 0 | 1))
        || width <= 0
        || height <= 0
        || width.checked_mul(4).is_none()
        || (half == 1 && (width | height) & 1 != 0)
        || wait_ms > i32::MAX as u32
    {
        return -1;
    }
    unsafe {
        read(
            |op, wait, plane| step(op as i32, wait, &mut plane.data, &mut plane.pitch),
            width,
            height,
            wgc == 1,
            has_frame == 1,
            half == 1,
            wait_ms,
        )
    }
}

unsafe fn read(
    mut step: impl FnMut(Op, u32, &mut Plane) -> i32,
    width: i32,
    height: i32,
    wgc: bool,
    has_frame: bool,
    half: bool,
    wait_ms: u32,
) -> i32 {
    let wait = if has_frame {
        wait_ms
    } else if wgc {
        450
    } else {
        100
    };
    let mut unused = Plane::default();
    let acquired = step(Op::Acquire, wait, &mut unused);
    match acquired {
        0 => return 0,
        1 => (),
        2 if !wgc => (),
        _ => return -1,
    }
    let (mut src, mut dst) = (Plane::default(), Plane::default());
    let (mut mapped, mut locked) = (false, false);
    let mut result = 'copy: {
        if acquired == 2 && has_frame {
            break 'copy 0;
        }
        if step(Op::Map, 0, &mut src) != 1 {
            break 'copy -1;
        }
        mapped = true;
        if src.pitch <= 0 || Rows::new(src.data, src.pitch, width, height).is_none() {
            break 'copy -1;
        }
        if !has_frame {
            match unsafe { rd_frame_empty(src.data, src.pitch, width, height) } {
                0 => (),
                1 => break 'copy 0,
                _ => break 'copy -1,
            }
        }
        if step(Op::Lock, 0, &mut dst) != 1 {
            break 'copy -1;
        }
        locked = true;
        unsafe {
            if half {
                rd_frame_copy_half(
                    src.data,
                    src.pitch,
                    dst.data,
                    dst.pitch,
                    width / 2,
                    height / 2,
                )
            } else {
                rd_frame_copy(src.data, src.pitch, dst.data, dst.pitch, width, height)
            }
        }
    };
    // Always unwind all successful operations, even after an earlier failure.
    // WGC's typed adapter closes its borrowed pool frames before Map.
    for (needed, op) in [
        (locked, Op::Unlock),
        (mapped, Op::Unmap),
        (!wgc, Op::Release),
    ] {
        if needed && step(op, 0, &mut unused) != 1 {
            result = -1;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{
        Op::{self, *},
        read,
    };

    fn run(
        wgc: bool,
        previous: bool,
        acquired: i32,
        empty: bool,
        fail: Option<Op>,
    ) -> (i32, Vec<Op>, [u8; 16]) {
        let mut src = if empty { [0; 16] } else { [30; 16] };
        let mut dst = [99; 16];
        let mut calls = vec![];
        let result = unsafe {
            read(
                |op, wait, plane| {
                    calls.push(op);
                    if fail == Some(op) {
                        return -1;
                    }
                    match op {
                        Acquire => {
                            assert_eq!(
                                wait,
                                if previous {
                                    16
                                } else if wgc {
                                    450
                                } else {
                                    100
                                }
                            );
                            return acquired;
                        }
                        Map => {
                            plane.data = src.as_mut_ptr();
                            plane.pitch = 8;
                        }
                        Lock => {
                            plane.data = dst.as_mut_ptr();
                            plane.pitch = if wgc { 4 } else { 8 };
                        }
                        _ => {}
                    }
                    1
                },
                2,
                2,
                wgc,
                previous,
                wgc,
                16,
            )
        };
        (result, calls, dst)
    }

    #[test]
    fn idle_and_blank_initial_frames_leave_the_destination_untouched() {
        assert_eq!(
            run(false, false, 0, false, None),
            (0, vec![Acquire], [99; 16])
        );
        assert_eq!(
            run(false, true, 2, false, None),
            (0, vec![Acquire, Release], [99; 16])
        );
        assert_eq!(
            run(false, false, 1, true, None),
            (0, vec![Acquire, Map, Unmap, Release], [99; 16])
        );
        assert_eq!(run(false, true, 1, true, None).2, [0; 16]);
    }

    #[test]
    fn successful_frames_and_failures_release_each_lease_in_reverse_order() {
        let all = vec![Acquire, Map, Lock, Unlock, Unmap, Release];
        assert_eq!(
            run(false, false, 2, false, None),
            (1, all.clone(), [30; 16])
        );
        let (status, ops, bytes) = run(true, false, 1, false, None);
        assert_eq!((status, ops), (1, all[..5].to_vec()));
        assert_eq!(&bytes[..4], &[30, 30, 30, 255]);
        assert_eq!(&bytes[4..], &[99; 12]);
        for op in all.iter().copied() {
            let (status, actual, _) = run(false, true, 1, false, Some(op));
            assert_eq!(status, -1);
            assert_eq!(
                actual,
                match op {
                    Acquire => vec![Acquire],
                    Map => vec![Acquire, Map, Release],
                    Lock => vec![Acquire, Map, Lock, Unmap, Release],
                    _ => all.clone(),
                }
            );
        }
    }
}
