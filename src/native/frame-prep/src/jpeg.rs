//! JPEG output lives only until the host copies the bounded packet.
use super::Rows;
use std::{io::ErrorKind, ptr};

/// # Safety
/// The caller owns a locked BGRX or straight BGRA surface and writable,
/// disjoint output slots. Release a successful packet once with rd_frame_jpeg_free.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_frame_jpeg_encode(
    src: *const u8,
    stride: i32,
    width: i32,
    height: i32,
    alpha: i32,
    target_width: i32,
    target_height: i32,
    quality: i32,
    output: *mut *mut u8,
    jpeg_ms: *mut f64,
) -> i32 {
    let (Some(packet), Some(ms)) = (unsafe { output.as_mut() }, unsafe { jpeg_ms.as_mut() }) else {
        return -1;
    };
    *packet = ptr::null_mut();
    *ms = 0.0;
    if !matches!(alpha, 0 | 1) || Rows::new(src, stride, width, height).is_none() {
        return -1;
    }
    let result = unsafe {
        rd_video::encode_bitmap_jpeg(
            src,
            stride,
            [width, height],
            alpha == 1,
            [target_width, target_height],
            quality,
        )
    };
    match result {
        Ok((bytes, elapsed)) => {
            let length = bytes.len() as i32;
            *ms = elapsed;
            *packet = Box::into_raw(bytes.into_boxed_slice()).cast();
            length
        }
        Err(e) if e.kind() == ErrorKind::FileTooLarge => -2,
        Err(_) => -1,
    }
}

/// # Safety
/// Pass the unchanged packet and positive length from rd_frame_jpeg_encode
/// exactly once. The caller must not access the packet again.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_frame_jpeg_free(packet: *mut u8, length: i32) {
    if !packet.is_null() && (1..=2 * 1024 * 1024).contains(&length) {
        unsafe {
            drop(Box::from_raw(ptr::slice_from_raw_parts_mut(
                packet,
                length as usize,
            )))
        };
    }
}
