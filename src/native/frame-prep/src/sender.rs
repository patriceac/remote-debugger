//! One adaptive sender owns its comparison baseline and fallback history.
//! The returned packet owns all bytes needed for the encrypted write.
use super::{HEADER, MAX_BODY, Metadata, patch_limit, write_header};
use crate::{
    capture::{Baseline, Change, Size},
    encoder::Codec,
    pacing::should_fallback,
};
use std::{io, time::Instant};

const JPEG: i32 = 1;
const H264: i32 = 2;
const REGION: i32 = 4;

#[derive(Default)]
pub(crate) struct Sender {
    baseline: Baseline,
    slow: i32,
}

pub(crate) struct Sample<'a> {
    pub pixels: &'a [u8],
    pub size: Size,
    pub layout: &'a str,
    pub sequence: i64,
    pub timestamp: i64,
    pub capture_ms: f64,
    pub max_width: i32,
    pub quality: i32,
    pub fps: i32,
    pub regions: bool,
    pub gpu: bool,
    pub interactive: bool,
}

impl Sample<'_> {
    fn jpeg(&self, crop: Option<[i32; 4]>, quality: i32) -> io::Result<Vec<u8>> {
        let [x, y, width, height] = crop.unwrap_or([0, 0, self.size.width, self.size.height]);
        let source = Size { width, height };
        let target = source.target(self.max_width, false)?;
        if x < 0 || y < 0 || x > self.size.width - width || y > self.size.height - height {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let offset = ((y * self.size.width + x) * 4) as usize;
        // The entire packed source and clipped rectangle were validated before
        // lending this subregion. The encoder reads the original row stride.
        unsafe {
            rd_video::encode_bitmap_jpeg(
                self.pixels[offset..].as_ptr(),
                self.size.width * 4,
                [width, height],
                true,
                [target.width, target.height],
                quality,
            )
        }
        .map(|(data, _)| data)
    }

    fn finish(&self, start: Instant, kind: i32, prefix: &[u8], data: &[u8]) -> io::Result<Vec<u8>> {
        let len = prefix.len() + data.len();
        if len > MAX_BODY - HEADER {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let meta = Metadata {
            sequence: self.sequence,
            timestamp: self.timestamp,
            encode_ms: self.capture_ms + start.elapsed().as_secs_f64() * 1000.,
            kind,
        };
        let mut packet = Vec::with_capacity(4 + HEADER + len);
        packet.resize(4 + HEADER, 0);
        write_header(&mut packet, len as i32, &meta);
        packet.extend_from_slice(prefix);
        packet.extend_from_slice(data);
        Ok(packet)
    }
}

impl Sender {
    pub(crate) fn reset(&mut self) {
        self.baseline = Baseline::default();
    }

    pub(crate) fn sample(
        &mut self,
        s: Sample<'_>,
        codec: Option<&mut Codec>,
    ) -> io::Result<(Vec<u8>, bool)> {
        if s.sequence < 0 || s.size.bytes() != Some(s.pixels.len()) || s.layout.len() != 64 {
            self.reset();
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let video = codec.is_some();
        let flags = i32::from(s.regions)
            | (i32::from(video) << 1)
            | (i32::from(s.gpu) << 2)
            | (i32::from(s.interactive) << 3);
        let limit = patch_limit(s.size.width, s.size.height, s.max_width, flags);
        if limit > 0 {
            match self.baseline.update(s.size, s.layout, s.pixels)? {
                Change::Unchanged => return Ok((Vec::new(), false)),
                Change::Patch(rect) if i64::from(rect[2]) * i64::from(rect[3]) <= limit => {
                    let start = Instant::now();
                    let patch = s.jpeg(Some(rect), if video { 90 } else { s.quality })?;
                    if !video || patch.len() <= 48 * 1024 {
                        let [a, b] = u16::try_from(rect[0])
                            .map_err(|_| io::ErrorKind::InvalidInput)?
                            .to_be_bytes();
                        let [c, d] = u16::try_from(rect[1])
                            .map_err(|_| io::ErrorKind::InvalidInput)?
                            .to_be_bytes();
                        return Ok((s.finish(start, REGION, &[a, b, c, d], &patch)?, false));
                    }
                }
                _ => {}
            }
        } else {
            self.reset();
        }
        if let Some(codec) = codec {
            let start = Instant::now();
            if let Some(packet) = codec.frame(s.size, s.pixels, s.sequence)
                && (1..=MAX_BODY - HEADER).contains(&packet.len())
                && should_fallback(start.elapsed().as_secs_f64() * 1000., s.fps, &mut self.slow)
                    == 0
            {
                return Ok((s.finish(start, H264, &[], &packet)?, false));
            }
            self.slow = 0;
        }
        let start = Instant::now();
        let jpeg = s.jpeg(None, s.quality)?;
        Ok((s.finish(start, JPEG, &[], &jpeg)?, video))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn picture(pixels: &[u8]) -> Sample<'_> {
        Sample {
            sequence: 7,
            timestamp: 123,
            capture_ms: 1.5,
            pixels,
            layout: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            size: Size {
                width: 320,
                height: 240,
            },
            max_width: 320,
            quality: 75,
            fps: 30,
            regions: true,
            gpu: true,
            interactive: false,
        }
    }
    #[test]
    fn full_patch_unchanged_and_reset_roundtrip() {
        let mut pixels = vec![0xff; 320 * 240 * 4];
        let mut sender = Sender::default();
        let mut decoder = rd_video::Decoder::new(false, true).unwrap();
        let mut submit = |s: &mut Sender, p: Sample<'_>| {
            let (packet, fallback) = s.sample(p, None).unwrap();
            assert!(!fallback);
            if packet.is_empty() {
                return (0, 0);
            }
            assert_eq!(
                u32::from_be_bytes(packet[..4].try_into().unwrap()),
                packet.len() as u32 - 4
            );
            assert_eq!(i64::from_be_bytes(packet[5..13].try_into().unwrap()), 7);
            if packet[4] == 4 {
                assert_eq!(packet[29..33], [0, 16, 0, 32]);
            }
            let frame = decoder.decode(packet[4], &packet[29..]).unwrap().unwrap();
            (i32::from(packet[4]), frame.pixels()[(40 * 320 + 24) * 4])
        };
        assert_eq!(submit(&mut sender, picture(&pixels)), (JPEG, 255));
        assert_eq!(submit(&mut sender, picture(&pixels)), (0, 0));
        for y in 32..48 {
            for x in 16..32 {
                let i = (y * 320 + x) * 4;
                pixels[i..i + 3].fill(0);
            }
        }
        assert_eq!(submit(&mut sender, picture(&pixels)), (REGION, 0));
        sender.reset();
        assert_eq!(submit(&mut sender, picture(&pixels)), (JPEG, 0));
        assert!(sender.sample(picture(&pixels[..4]), None).is_err());
    }
    #[test]
    #[ignore = "requires pinned FFmpeg DLLs beside the test executable in codecs"]
    fn h264_and_fallback_on_source_resize() {
        let pixels = vec![0xff; 320 * 240 * 4];
        let p = picture(&pixels);
        let mut codec = Codec::new(p.size, p.size, 30, 65, false).unwrap();
        let mut sender = Sender::default();
        let (packet, fallback) = sender.sample(p, Some(&mut codec)).unwrap();
        assert!(!fallback);
        assert_eq!(packet[4], 2);
        let mut decoder = rd_video::Decoder::new(true, false).unwrap();
        let frame = decoder.decode(2, &packet[29..]).unwrap().unwrap();
        assert_eq!((frame.width, frame.height), (320, 240));
        let mut p = picture(&pixels[..320 * 120 * 4]);
        p.size.height = 120;
        let (packet, fallback) = sender.sample(p, Some(&mut codec)).unwrap();
        assert_eq!((packet[4], fallback), (1, true));
    }
}
