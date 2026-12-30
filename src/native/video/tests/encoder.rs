use rd_video::{Decoder, EncodeSettings, Encoder, Frame};
use std::io;

fn surface(w: u32, h: u32, patch: bool) -> Frame {
    let mut pixels = [0, 0, 255, 0].repeat((w * h) as usize);
    if patch {
        for y in 17..32 {
            for x in 49..64 {
                let i = (y * w + x) as usize * 4;
                pixels[i..i + 4].copy_from_slice(&[255, 0, 0, 0]);
            }
        }
    }
    Frame::from_bgra(w, h, pixels).unwrap()
}

#[test]
fn jpeg_sender_suppresses_unchanged_frames_until_discontinuity() -> io::Result<()> {
    let mut encoder = Encoder::new(EncodeSettings {
        h264: false,
        jpeg_regions: true,
        ..Default::default()
    })?;
    let mut decoder = Decoder::new(false, true)?;
    let orig = surface(160, 128, false);
    let changed = surface(160, 128, true);
    let first = encoder.encode(&orig, 0, false)?.unwrap();
    assert_eq!(first.kind, 1);
    decoder.decode(first.kind, &first.payload)?;
    assert!(encoder.encode(&orig, 1, false)?.is_none());
    let delta = encoder.encode(&changed, 1, false)?.unwrap();
    assert_eq!((delta.kind, &delta.payload[..4]), (4, &[0, 48, 0, 16][..]));
    let next = decoder.decode(delta.kind, &delta.payload)?.unwrap();
    assert!(next.pixels()[(25 * 160 + 56) * 4] > 230);
    assert_eq!(encoder.encode(&changed, 4, false)?.unwrap().kind, 1);
    encoder.reset();
    assert_eq!(encoder.encode(&changed, 5, false)?.unwrap().kind, 1);
    let scaled = surface(640, 360, false).jpeg(320, 80)?;
    let display = decoder.decode(1, &scaled)?.unwrap();
    assert_eq!((display.width, display.height), (320, 180));
    assert!(display.has_visible_pixels());
    assert!(!Frame::from_bgra(16, 8, vec![0; 16 * 8 * 4])?.has_visible_pixels());
    Ok(())
}

#[test]
#[ignore = "requires pinned FFmpeg DLLs beside the test executable in codecs"]
fn software_h264_idr_after_reset_and_jpeg_patch() -> io::Result<()> {
    let mut encoder = Encoder::new(EncodeSettings {
        prefer_hardware: false,
        jpeg_regions: true,
        gpu_source: true,
        ..Default::default()
    })?;
    let mut decoder = Decoder::new(true, true)?;
    let orig = surface(320, 180, false);
    let changed = surface(320, 180, true);
    let first = encoder.encode(&orig, 0, false)?.unwrap();
    assert_eq!(first.kind, 2, "{:?}", first.fallback_reason);
    assert_eq!(first.encoder, Some("libx264"));
    let picture = decoder.decode(first.kind, &first.payload)?.unwrap();
    assert!(picture.pixels()[2] > 240);
    let delta = encoder.encode(&changed, 1, false)?.unwrap();
    assert_eq!((delta.kind, delta.codec), (4, "h264"));
    let next = decoder.decode(delta.kind, &delta.payload)?.unwrap();
    assert!(next.pixels()[(25 * 320 + 56) * 4] > 230);
    encoder.reset();
    let idr = encoder.encode(&changed, 2, false)?.unwrap();
    let next = Decoder::new(true, false)?.decode(2, &idr.payload)?.unwrap();
    assert!(next.pixels()[(25 * 320 + 56) * 4] > 230);
    Ok(())
}

#[test]
fn preview_is_a_full_jpeg_before_starting_a_codec() -> io::Result<()> {
    let mut encoder = Encoder::new(EncodeSettings {
        preview_frames: 1,
        prefer_hardware: false,
        ..Default::default()
    })?;
    let image = surface(1920, 1080, true);
    let first = encoder.encode(&image, 0, false)?.unwrap();
    assert_eq!((first.kind, first.width, first.height), (1, 960, 540));
    let decoded = Decoder::new(false, false)?
        .decode(1, &first.payload)?
        .unwrap();
    assert_eq!((decoded.width, decoded.height), (960, 540));
    Ok(())
}

#[test]
fn cold_codec_failure_keeps_a_displayable_jpeg() -> io::Result<()> {
    let mut encoder = Encoder::new(EncodeSettings {
        prefer_hardware: false,
        ..Default::default()
    })?;
    let output = encoder.encode(&surface(64, 48, false), 0, false)?.unwrap();
    if rd_video::h264_available() {
        assert_eq!(output.kind, 2);
    } else {
        assert_eq!(output.kind, 1);
        assert!(output.fallback_reason.is_some());
        assert!(
            Decoder::new(false, false)?
                .decode(1, &output.payload)?
                .is_some()
        );
    }
    Ok(())
}
