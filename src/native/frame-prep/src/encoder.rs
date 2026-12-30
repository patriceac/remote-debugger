//! A single encoder per negotiated stream. The host holds the bitmap read
//! lock through this call and copies the encoded packet before reuse.
use super::Rows;
use rd_video::{BitmapEncoder, EncodeSettings};
use std::{ffi::c_char, ptr};

pub struct Codec {
    encoder: BitmapEncoder,
    pub(super) width: i32,
    pub(super) height: i32,
    packet: Vec<u8>,
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_frame_h264_open(
    width: i32,
    height: i32,
    target_width: i32,
    target_height: i32,
    fps: i32,
    quality: i32,
    prefer_hardware: i32,
) -> *mut Codec {
    let settings = EncodeSettings {
        fps: fps as u32,
        quality: quality.clamp(30, 95) as u32,
        prefer_hardware: prefer_hardware == 1,
        ..Default::default()
    };
    let Ok(encoder) = BitmapEncoder::new(
        [width as u32, height as u32],
        [target_width as u32, target_height as u32],
        settings,
    ) else {
        return ptr::null_mut();
    };
    Box::into_raw(Box::new(Codec {
        encoder,
        width,
        height,
        packet: Vec::new(),
    }))
}

/// # Safety
/// `codec` is a live, exclusively borrowed handle issued by rd_frame_h264_open.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_frame_h264_name(codec: *const Codec) -> *const c_char {
    match unsafe { codec.as_ref() }.and_then(|c| c.encoder.name()) {
        Some("h264_nvenc") => c"h264_nvenc".as_ptr(),
        Some("h264_qsv") => c"h264_qsv".as_ptr(),
        Some("h264_amf") => c"h264_amf".as_ptr(),
        Some("h264_mf") => c"h264_mf".as_ptr(),
        Some("libx264") => c"libx264".as_ptr(),
        _ => ptr::null(),
    }
}

/// # Safety
/// The caller owns an exclusive live handle and a writable, aligned
/// `output` slot. All visible input rows remain readable for this call.
/// The returned packet is borrowed until the next encode or close.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_frame_h264_encode(
    codec: *mut Codec,
    pixels: *const u8,
    pitch: i32,
    sequence: i64,
    output: *mut *const u8,
) -> i32 {
    let Some(output) = (unsafe { output.as_mut() }) else {
        return -1;
    };
    *output = ptr::null();
    let Some(c) = (unsafe { codec.as_mut() }) else {
        return -1;
    };
    let Some(rows) = Rows::new(pixels, pitch, c.width, c.height) else {
        return -1;
    };
    if sequence < 0 {
        return -1;
    }
    let input = c.encoder.pixels();
    if rows.stride == rows.bytes as isize {
        unsafe { ptr::copy_nonoverlapping(pixels, input.as_mut_ptr(), input.len()) };
    } else {
        for (i, dst) in input.chunks_exact_mut(rows.bytes).enumerate() {
            dst.copy_from_slice(unsafe { rows.row(i) });
        }
    }
    let Ok(packet) = c.encoder.encode(sequence) else {
        return -1;
    };
    c.packet = packet;
    *output = c.packet.as_ptr();
    c.packet.len() as i32
}

/// # Safety
/// A non-null handle must come from rd_frame_h264_open. Close once, after
/// the last encode and the last use of the packet, with no pending call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_frame_h264_close(codec: *mut Codec) {
    if !codec.is_null() {
        unsafe { drop(Box::from_raw(codec)) };
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_frame_h264_available() -> i32 {
    i32::from(rd_video::check_runtime().is_ok())
}

pub struct Playback {
    decoder: rd_video::Decoder,
    frame: Option<rd_video::Frame>,
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_video_decoder_open(h264: i32, regions: i32) -> *mut Playback {
    if !matches!(h264, 0 | 1) || !matches!(regions, 0 | 1) {
        return ptr::null_mut();
    }
    let Ok(decoder) = rd_video::Decoder::new(h264 == 1, regions == 1) else {
        return ptr::null_mut();
    };
    Box::into_raw(Box::new(Playback {
        decoder,
        frame: None,
    }))
}

/// # Safety
/// Caller owns a live, exclusive decoder, a readable packet and three
/// distinct, aligned output slots. Pixels expire at next decode or close.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_video_decode(
    decoder: *mut Playback,
    kind: i32,
    packet: *const u8,
    size: i32,
    pixels: *mut *const u8,
    width: *mut i32,
    height: *mut i32,
) -> i32 {
    if pixels.is_null() || width.is_null() || height.is_null() {
        return -1;
    }
    let Some(state) = (unsafe { decoder.as_mut() }) else {
        return -1;
    };
    state.frame = None;
    unsafe {
        *pixels = ptr::null();
        *width = 0;
        *height = 0;
    }
    if !matches!(kind, 1 | 2 | 4) || packet.is_null() || size <= 0 {
        return -1;
    }
    match state.decoder.decode(kind as u8, unsafe {
        std::slice::from_raw_parts(packet, size as usize)
    }) {
        Ok(Some(frame)) => {
            unsafe {
                *pixels = frame.pixels().as_ptr();
                *width = frame.width as i32;
                *height = frame.height as i32;
            }
            state.frame = Some(frame);
            1
        }
        Ok(None) => 0,
        Err(_) => -1,
    }
}

/// # Safety
/// Only close a handle from rd_video_decoder_open, once, with all borrows ended.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_video_decoder_close(decoder: *mut Playback) {
    if !decoder.is_null() {
        unsafe { drop(Box::from_raw(decoder)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn jpeg_region_uses_only_the_negotiated_stream_canvas() {
        let red = include_bytes!("../../video/testdata/red.jpg");
        let blue = include_bytes!("../../video/testdata/blue.jpg");
        let patch = [&[0, 19, 0, 25][..], blue].concat();
        for regions in [0, 1] {
            let d = rd_video_decoder_open(0, regions);
            assert!(!d.is_null());
            let decode = |kind, packet: &[u8]| {
                let (mut output, mut w, mut h) = (ptr::null(), 0, 0);
                // SAFETY: single owner, one complete packet, pixels read before the next call.
                unsafe {
                    let result = rd_video_decode(
                        d,
                        kind,
                        packet.as_ptr(),
                        packet.len() as i32,
                        &mut output,
                        &mut w,
                        &mut h,
                    );
                    if result != 1 {
                        assert_eq!((result, output, w, h), (-1, ptr::null(), 0, 0));
                        return None;
                    }
                    assert_eq!((w, h), (24, 32));
                    Some((*output.add(2), *output.add(24 * 32 * 4 - 4)))
                }
            };
            assert!(decode(4, &patch).is_none());
            assert!(decode(257, red).is_none());
            assert!(decode(1, red).is_some_and(|(r, b)| r > 248 && b < 5));
            let updated = decode(4, &patch);
            assert_eq!(
                updated.is_some_and(|(r, b)| r > 248 && b > 248),
                regions == 1
            );
            unsafe { rd_video_decoder_close(d) };
        }
    }

    #[test]
    #[ignore = "requires pinned FFmpeg DLLs beside the test executable in codecs"]
    fn signed_stride_roundtrip_and_closed_layout() {
        let (w, h, pitch) = (320, 240, 1296);
        let mut pixels = vec![0u8; h * pitch];
        for row in pixels.chunks_exact_mut(pitch).take(h / 2) {
            for px in row[..w * 4].as_chunks_mut::<4>().0 {
                px.copy_from_slice(&[0, 0, 255, 255]);
            }
        }
        let e = rd_frame_h264_open(w as i32, h as i32, 160, 120, 30, 65, 0);
        let d = rd_video_decoder_open(1, 0);
        assert!(!e.is_null() && !d.is_null());
        // SAFETY: sole owner of both handles, read before reuse, each input row fits the allocated buffer.
        unsafe {
            let mut packet = ptr::null();
            assert_eq!(
                rd_frame_h264_encode(e, pixels.as_ptr(), 1, 0, &mut packet),
                -1
            );
            for (i, stride) in [pitch as i32, -(pitch as i32)].into_iter().enumerate() {
                let src = pixels
                    .as_ptr()
                    .add(if stride > 0 { 0 } else { (h - 1) * pitch });
                let length = rd_frame_h264_encode(e, src, stride, i as i64, &mut packet);
                assert!(length > 0);
                let (mut output, mut width, mut height) = (ptr::null(), 0, 0);
                assert_eq!(
                    rd_video_decode(d, 2, packet, length, &mut output, &mut width, &mut height),
                    1
                );
                assert_eq!((width, height), (160, 120));
                assert_eq!(*output.add(2) > 160, stride > 0);
                assert_eq!(*output.add(119 * 160 * 4 + 2) > 160, stride < 0);
            }
            rd_video_decoder_close(d);
            rd_frame_h264_close(e);
        }
    }
}
