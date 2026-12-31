//! One negotiated H.264 encoder per visible stream.
use crate::capture::Size;
use rd_video::{BitmapEncoder, EncodeSettings};

pub(crate) struct Codec {
    encoder: BitmapEncoder,
    source: Size,
}

impl Codec {
    pub(crate) fn new(
        source: Size,
        target: Size,
        fps: i32,
        quality: i32,
        hardware: bool,
    ) -> Option<Self> {
        let settings = EncodeSettings {
            fps: fps as u32,
            quality: quality.clamp(30, 95) as u32,
            prefer_hardware: hardware,
            ..Default::default()
        };
        let encoder = BitmapEncoder::new(
            [source.width as u32, source.height as u32],
            [target.width as u32, target.height as u32],
            settings,
        )
        .ok()?;
        Some(Self { encoder, source })
    }

    pub(crate) fn name(&self) -> Option<&str> {
        self.encoder.name()
    }

    pub(crate) fn frame(&mut self, size: Size, pixels: &[u8], sequence: i64) -> Option<Vec<u8>> {
        if size != self.source || sequence < 0 || self.encoder.pixels().len() != pixels.len() {
            return None;
        }
        self.encoder.pixels().copy_from_slice(pixels);
        self.encoder.encode(sequence).ok()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn jpeg_region_uses_only_the_negotiated_stream_canvas() {
        let red = include_bytes!("../../video/testdata/red.jpg");
        let blue = include_bytes!("../../video/testdata/blue.jpg");
        let patch = [&[0, 19, 0, 25][..], blue].concat();
        for regions in [false, true] {
            let mut decoder = rd_video::Decoder::new(false, regions).unwrap();
            let mut decode = |kind, packet: &[u8]| {
                let frame = decoder.decode(kind, packet).ok()??;
                assert_eq!((frame.width, frame.height), (24, 32));
                let pixels = frame.pixels();
                Some((pixels[2], pixels[24 * 32 * 4 - 4]))
            };
            assert!(decode(4, &patch).is_none());
            assert!(decode(1, red).is_some_and(|(r, b)| r > 248 && b < 5));
            let updated = decode(4, &patch);
            assert_eq!(updated.is_some_and(|(r, b)| r > 248 && b > 248), regions);
        }
    }
}
