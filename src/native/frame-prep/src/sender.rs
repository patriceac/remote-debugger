//! One adaptive sender owns its comparison baseline, fallback history and
//! complete wire packet. The host writes the packet after releasing the bitmap.
use super::{HEADER, MAX_BODY, Metadata, rd_stream_patch, write_header};
use crate::{
    Rows,
    capture::{Pool, Size, rd_capture_create, rd_capture_dimensions, rd_capture_region},
    encoder::{Codec, rd_frame_h264_encode},
    pacing::rd_frame_fallback,
};
use std::{io::ErrorKind, ptr, slice, time::Instant};

const JPEG: i32 = 1;
const H264: i32 = 2;
const REGION: i32 = 4;
const INVALID: i32 = -1;
const TOO_LARGE: i32 = -2;

#[derive(Default)]
pub struct Sender {
    baseline: Option<Box<Pool>>,
    slow: i32,
    packet: Vec<u8>,
}

#[repr(C)]
pub struct Picture {
    sequence: i64,
    timestamp: i64,
    capture_ms: f64,
    pixels: *const u8,
    layout: *const u16,
    layout_len: i32,
    source: Size,
    stride: i32,
    max_width: i32,
    quality: i32,
    fps: i32,
    flags: i32,
}

impl Picture {
    // All callers have already validated the full surface and use either the
    // clipped, tile-aligned region from rd_capture_region or the whole image.
    fn jpeg(&self, crop: Option<[i32; 4]>, quality: i32) -> Result<Vec<u8>, i32> {
        let [x, y, width, height] = crop.unwrap_or([0, 0, self.source.width, self.source.height]);
        let source = Size { width, height };
        let mut target = source;
        if rd_capture_dimensions(source, self.max_width, 0, &mut target) != 1 {
            return Err(INVALID);
        }
        let offset = y as isize * self.stride as isize + x as isize * 4;
        unsafe {
            rd_video::encode_bitmap_jpeg(
                self.pixels.offset(offset),
                self.stride,
                [width, height],
                self.flags & 16 != 0,
                [target.width, target.height],
                quality,
            )
        }
        .map(|(data, _)| data)
        .map_err(|e| {
            if e.kind() == ErrorKind::FileTooLarge {
                TOO_LARGE
            } else {
                INVALID
            }
        })
    }
}

impl Sender {
    fn finish(
        &mut self,
        p: &Picture,
        start: Instant,
        kind: i32,
        prefix: &[u8],
        data: &[u8],
    ) -> i32 {
        let len = prefix.len() + data.len();
        if len > MAX_BODY - HEADER {
            return TOO_LARGE;
        }
        let meta = Metadata {
            sequence: p.sequence,
            timestamp: p.timestamp,
            encode_ms: p.capture_ms + start.elapsed().as_secs_f64() * 1000.,
            kind,
        };
        self.packet.clear();
        self.packet.reserve(4 + HEADER + len);
        self.packet.resize(4 + HEADER, 0);
        write_header(&mut self.packet, len as i32, &meta);
        self.packet.extend_from_slice(prefix);
        self.packet.extend_from_slice(data);
        self.packet.len() as i32
    }

    fn encode(
        &mut self,
        p: &Picture,
        codec: Option<&mut Codec>,
        fallback: &mut i32,
    ) -> Result<i32, i32> {
        let Size { width, height } = p.source;
        if p.sequence < 0 || Rows::new(p.pixels, p.stride, width, height).is_none() {
            return Err(INVALID);
        }
        let video = codec.is_some();
        let limit = rd_stream_patch(
            width,
            height,
            p.max_width,
            p.flags | if video { 2 } else { 0 },
        );
        if limit > 0 && p.flags & 16 != 0 {
            if self.baseline.as_ref().is_none_or(|b| b.full != p.source) {
                let pool = rd_capture_create(p.source, 0);
                if pool.is_null() {
                    return Err(INVALID);
                }
                self.baseline = Some(unsafe { Box::from_raw(pool) });
            }
            let mut rect = [0; 4];
            let result = unsafe {
                rd_capture_region(
                    self.baseline.as_mut().unwrap(),
                    p.pixels,
                    p.stride,
                    p.layout,
                    p.layout_len,
                    &mut rect,
                )
            };
            let [x, y, w, h] = rect;
            match result {
                1 => return Ok(0),
                2 if i64::from(w) * i64::from(h) <= limit => {
                    let start = Instant::now();
                    let patch = p.jpeg(Some(rect), if video { 90 } else { p.quality })?;
                    if !video || patch.len() <= 48 * 1024 {
                        let [a, b] = u16::try_from(x).map_err(|_| INVALID)?.to_be_bytes();
                        let [c, d] = u16::try_from(y).map_err(|_| INVALID)?.to_be_bytes();
                        return Ok(self.finish(p, start, REGION, &[a, b, c, d], &patch));
                    }
                }
                0 | 2 => {}
                _ => return Err(INVALID),
            }
        } else {
            self.baseline = None;
        }
        if let Some(codec) = codec {
            let start = Instant::now();
            let mut packet = ptr::null();
            let length = if (width, height) == (codec.width, codec.height) {
                unsafe { rd_frame_h264_encode(codec, p.pixels, p.stride, p.sequence, &mut packet) }
            } else {
                -1
            };
            if packet.is_null() || !(1..=(MAX_BODY - HEADER) as i32).contains(&length) {
                *fallback = 1;
            } else if rd_frame_fallback(
                start.elapsed().as_secs_f64() * 1000.,
                p.fps,
                &mut self.slow,
            ) != 0
            {
                *fallback = 2;
            } else {
                // The encoder retains this packet until its next write or close.
                let bytes = unsafe { slice::from_raw_parts(packet, length as usize) };
                return Ok(self.finish(p, start, H264, &[], bytes));
            }
            self.slow = 0;
        }
        let start = Instant::now();
        let jpeg = p.jpeg(None, p.quality)?;
        Ok(self.finish(p, start, JPEG, &[], &jpeg))
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_sender_create() -> *mut Sender {
    Box::into_raw(Box::new(Sender::default()))
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_sender_reset(sender: &mut Sender) {
    sender.baseline = None;
}

/// # Safety
/// Caller exclusively owns sender and the optional codec. During this call
/// each logical scanline and the UTF-16 layout are readable, separate from
/// both output slots. The complete packet expires at next encode or close.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_sender_encode(
    sender: &mut Sender,
    codec: *mut Codec,
    picture: &Picture,
    packet: &mut *const u8,
    fallback: &mut i32,
) -> i32 {
    *packet = ptr::null();
    *fallback = 0;
    let length = sender
        .encode(picture, unsafe { codec.as_mut() }, fallback)
        .unwrap_or_else(|e| e);
    if length > 0 {
        *packet = sender.packet.as_ptr();
    }
    length
}

/// # Safety
/// Return each owned sender exactly once after the last packet borrow ends.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_sender_close(sender: *mut Sender) {
    if !sender.is_null() {
        unsafe { drop(Box::from_raw(sender)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::{rd_frame_h264_close, rd_frame_h264_open};

    fn picture(pixels: &[u8]) -> Picture {
        Picture {
            sequence: 7,
            timestamp: 123,
            capture_ms: 1.5,
            pixels: pixels.as_ptr(),
            layout: [65u16].as_ptr(),
            layout_len: 1,
            source: Size {
                width: 320,
                height: 240,
            },
            stride: 320 * 4,
            max_width: 320,
            quality: 75,
            fps: 30,
            flags: 1 | 4 | 16,
        }
    }

    #[test]
    fn full_patch_unchanged_and_reset_roundtrip() {
        let mut pixels = vec![0xff; 320 * 240 * 4];
        let mut p = picture(&pixels);
        let mut sender = Sender::default();
        let mut decoder = rd_video::Decoder::new(false, true).unwrap();
        let (mut output, mut fallback) = (ptr::null(), 0);
        let mut submit = |s: &mut Sender, p: &Picture| {
            let n = unsafe { rd_sender_encode(s, ptr::null_mut(), p, &mut output, &mut fallback) };
            assert_eq!(fallback, 0);
            if n <= 0 {
                assert!(output.is_null());
                return (n, 0);
            }
            let packet = unsafe { slice::from_raw_parts(output, n as usize) };
            assert_eq!(
                u32::from_be_bytes(packet[..4].try_into().unwrap()),
                n as u32 - 4
            );
            assert_eq!(
                i64::from_be_bytes(packet[5..13].try_into().unwrap()),
                p.sequence
            );
            if packet[4] == 4 {
                assert_eq!(packet[29..33], [0, 16, 0, 32]);
            }
            let frame = decoder.decode(packet[4], &packet[29..]).unwrap().unwrap();
            (i32::from(packet[4]), frame.pixels()[(40 * 320 + 24) * 4])
        };
        assert_eq!(submit(&mut sender, &p), (JPEG, 255));
        assert_eq!(submit(&mut sender, &p), (0, 0));
        for y in 32..48 {
            for x in 16..32 {
                let i = (y * 320 + x) * 4;
                pixels[i..i + 3].fill(0);
            }
        }
        p.pixels = pixels.as_ptr();
        p.sequence += 1;
        assert_eq!(submit(&mut sender, &p), (REGION, 0));
        rd_sender_reset(&mut sender);
        assert_eq!(submit(&mut sender, &p), (JPEG, 0));
        p.stride = 4;
        assert_eq!(submit(&mut sender, &p), (INVALID, 0));
    }

    #[test]
    #[ignore = "requires pinned FFmpeg DLLs beside the test executable in codecs"]
    fn h264_and_fallback_on_source_resize() {
        let pixels = vec![0xff; 320 * 240 * 4];
        let mut p = picture(&pixels);
        let codec = rd_frame_h264_open(320, 240, 320, 240, 30, 65, 0);
        assert!(!codec.is_null());
        let mut sender = Sender::default();
        let (mut output, mut fallback) = (ptr::null(), 0);
        unsafe {
            let n = rd_sender_encode(&mut sender, codec, &p, &mut output, &mut fallback);
            assert!(n > 29);
            assert_eq!((*output.add(4), fallback), (2, 0));
            let mut decoder = rd_video::Decoder::new(true, false).unwrap();
            let picture = decoder
                .decode(2, slice::from_raw_parts(output.add(29), n as usize - 29))
                .unwrap()
                .unwrap();
            assert_eq!((picture.width, picture.height), (320, 240));
            p.source.height = 120;
            let n = rd_sender_encode(&mut sender, codec, &p, &mut output, &mut fallback);
            assert!(n > 29);
            assert_eq!((*output.add(4), fallback), (1, 1));
            rd_frame_h264_close(codec);
        }
    }
}
