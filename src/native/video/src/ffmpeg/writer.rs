use super::{EAGAIN, EOF, NativeCodec, Ptr, Runtime, check};
use crate::{Frame, MAX_PACKET, invalid, size};
use std::{
    ffi::CString,
    io,
    ptr::{null, null_mut},
    sync::atomic::{AtomicU8, Ordering},
};

// AVCodecContext prefix through pix_fmt, from the pinned avcodec-63 headers.
// The library allocates the real structure. Other fields use named AVOptions.
#[repr(C)]
struct Context {
    class: Ptr,
    log_level_offset: i32,
    codec_type: i32,
    codec: Ptr,
    codec_id: i32,
    codec_tag: u32,
    priv_data: Ptr,
    internal: Ptr,
    opaque: Ptr,
    bit_rate: i64,
    flags: i32,
    flags2: i32,
    extradata: Ptr,
    extradata_size: i32,
    time_base: [i32; 2],
    packet_time_base: [i32; 2],
    framerate: [i32; 2],
    delay: i32,
    width: i32,
    height: i32,
    coded_width: i32,
    coded_height: i32,
    aspect_ratio: [i32; 2],
    pixel_format: i32,
}

static UNAVAILABLE: AtomicU8 = AtomicU8::new(0);
const HARDWARE: [&str; 4] = ["h264_nvenc", "h264_qsv", "h264_amf", "h264_mf"];

pub struct Writer {
    codec: NativeCodec,
    pub name: &'static str,
    hardware: u8,
}

impl Writer {
    pub fn new(
        target: [u32; 2],
        fps: u32,
        quality: u32,
        prefer_hardware: bool,
    ) -> io::Result<Self> {
        size(target[0], target[1])?;
        if prefer_hardware {
            for (index, name) in HARDWARE.iter().enumerate() {
                let bit = 1 << index;
                if UNAVAILABLE.load(Ordering::Relaxed) & bit == 0 {
                    if let Ok(encoder) = Self::open(name, bit, target, fps, quality) {
                        return Ok(encoder);
                    }
                    UNAVAILABLE.fetch_or(bit, Ordering::Relaxed);
                }
            }
        }
        Self::open("libx264", 0, target, fps, quality)
    }

    fn open(
        name: &'static str,
        hardware: u8,
        [w, h]: [u32; 2],
        fps: u32,
        quality: u32,
    ) -> io::Result<Self> {
        let api = Runtime::get()?;
        let id = CString::new(name).unwrap();
        let crf = (39 - (quality.clamp(30, 95) as f64 * 0.18).round_ties_even() as i32)
            .clamp(20, 34)
            .to_string();
        let options: &[(&str, &str)] = match name {
            "h264_nvenc" => &[
                ("preset", "p2"),
                ("tune", "ull"),
                ("zerolatency", "1"),
                ("delay", "0"),
                ("rc", "constqp"),
                ("qp", &crf),
            ],
            "h264_qsv" => &[
                ("preset", "veryfast"),
                ("async_depth", "1"),
                ("look_ahead", "0"),
            ],
            "h264_amf" => &[
                ("usage", "ultralowlatency"),
                ("quality", "speed"),
                ("rc", "cqp"),
                ("qp_i", &crf),
                ("qp_p", &crf),
            ],
            "h264_mf" => &[("hw_encoding", "1"), ("scenario", "display_remoting")],
            _ => &[
                ("preset", "veryfast"),
                ("tune", "zerolatency"),
                ("crf", &crf),
            ],
        };
        // SAFETY: configuration is written only before opening a fresh codec,
        // using the public fields in the hash-pinned avcodec-63 ABI.
        unsafe {
            let encoder = (api.avcodec_find_encoder_by_name)(id.as_ptr());
            let codec = NativeCodec::allocate(api, encoder)?;
            let ctx = &mut *codec.context.cast::<Context>();
            let fmt = if hardware == 0 { c"yuv420p" } else { c"nv12" };
            let format = (api.av_get_pix_fmt)(fmt.as_ptr());
            if format < 0 || ctx.priv_data.is_null() || ctx.codec != encoder {
                return Err(invalid("Unsupported H.264 configuration"));
            }
            ctx.width = w as i32;
            ctx.height = h as i32;
            ctx.time_base = [1, fps as i32];
            ctx.framerate = [fps as i32, 1];
            ctx.pixel_format = format;
            ctx.bit_rate =
                (i64::from(w) * i64::from(h) * i64::from(fps) / 8).clamp(2_000_000, 20_000_000);
            let private = ctx.priv_data;
            check((api.av_opt_set_int)(codec.context, c"bf".as_ptr(), 0, 0))?;
            check((api.av_opt_set_int)(
                codec.context,
                c"g".as_ptr(),
                2 * i64::from(fps),
                0,
            ))?;
            for &(key, value) in options {
                let key = CString::new(key).unwrap();
                let value = CString::new(value).unwrap();
                check((api.av_opt_set)(private, key.as_ptr(), value.as_ptr(), 0))?;
            }
            check((api.avcodec_open2)(codec.context, encoder, null_mut()))?;
            (*codec.frame).format = format;
            (*codec.frame).width = w as i32;
            (*codec.frame).height = h as i32;
            check((api.av_frame_get_buffer)(codec.frame, 32))?;
            Ok(Self {
                codec,
                name,
                hardware,
            })
        }
    }

    pub fn hardware_failed(&self) -> bool {
        if self.hardware == 0 {
            return false;
        }
        UNAVAILABLE.fetch_or(self.hardware, Ordering::Relaxed);
        true
    }

    pub fn encode(&mut self, frame: &Frame, sequence: i64) -> io::Result<Vec<u8>> {
        let c = &mut self.codec;
        let api = c.api;
        let (w, h) = (frame.width as i32, frame.height as i32);
        // SAFETY: frame is checked before use, well padded for swscale, and
        // kept live for the conversion. Every packet is copied before unref.
        unsafe {
            check((api.av_frame_make_writable)(c.frame))?;
            let dst = &mut *c.frame;
            c.scaler = (api.sws_getCachedContext)(
                c.scaler,
                w,
                h,
                c.bgra,
                dst.width,
                dst.height,
                dst.format,
                1,
                null_mut(),
                null_mut(),
                null(),
            );
            if c.scaler.is_null() {
                return Err(invalid("Cannot create H.264 pixel converter"));
            }
            let mut src = [null(); 8];
            src[0] = frame.pixels().as_ptr();
            let stride = [w * 4, 0, 0, 0, 0, 0, 0, 0];
            let rows = (api.sws_scale)(
                c.scaler,
                src.as_ptr(),
                stride.as_ptr(),
                0,
                h,
                dst.data.as_ptr().cast(),
                dst.linesize.as_ptr(),
            );
            if rows != dst.height {
                return Err(invalid("Incomplete H.264 conversion"));
            }
            dst.pts = sequence;
            check((api.avcodec_send_frame)(c.context, c.frame))?;
            let mut data = Vec::new();
            loop {
                let result = (api.avcodec_receive_packet)(c.context, c.packet);
                if matches!(result, EAGAIN | EOF) {
                    break;
                }
                check(result)?;
                let packet = &*c.packet;
                if packet.data.is_null()
                    || packet.size <= 0
                    || packet.size as usize > MAX_PACKET - data.len()
                {
                    return Err(invalid("Invalid or oversized H.264 packet"));
                }
                data.extend_from_slice(std::slice::from_raw_parts(
                    packet.data,
                    packet.size as usize,
                ));
                (api.av_packet_unref)(c.packet);
            }
            if data.is_empty() {
                return Err(invalid("H.264 encoder buffered the frame"));
            }
            Ok(data)
        }
    }
}
