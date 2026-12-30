use rd_video::{Cursor, CursorPosition, Decoder, h264_available, paint};
use std::{io, ptr::null_mut};
use windows_sys::Win32::Graphics::Gdi::*;

// Synthetic solid-color JPEGs. The H.264 fixtures are two Annex B packets
// produced independently by libx264 at 62x34, yuv420p and zerolatency. Only
// the second packet changes half of the frame. It depends on the first IDR.
const RED: &[u8] = include_bytes!("../testdata/red.jpg");
const BLUE: &[u8] = include_bytes!("../testdata/blue.jpg");
const IDR: &[u8] = include_bytes!("../testdata/initial.h264");
const DELTA: &[u8] = include_bytes!("../testdata/delta.h264");

#[test]
fn jpeg_delta_is_bounded_and_never_mutates_a_presented_surface() -> io::Result<()> {
    let mut decoder = Decoder::new(false, true)?;
    let patch = [&[0, 19, 0, 25][..], BLUE].concat();
    assert!(decoder.decode(4, &patch).is_err());
    let first = decoder.decode(1, RED)?.unwrap();
    assert_eq!((first.width, first.height), (24, 32));
    let (width, height, image) = first.jpeg_bounded(16, 85)?;
    let portrait = Decoder::new(false, false)?.decode(1, &image)?.unwrap();
    assert_eq!((width, height), (12, 16));
    assert_eq!((portrait.width, portrait.height), (width, height));
    assert_eq!(first.pixels().len(), 24 * 32 * 4);
    assert_eq!(first.pixels()[3], 255);
    assert!(first.pixels()[2] > 248);
    let next = decoder.decode(4, &patch)?.unwrap();
    assert_eq!(&first.pixels()[..4], &next.pixels()[..4]);
    assert!(next.pixels()[(25 * 24 + 19) * 4] > 248);
    assert!(next.pixels()[24 * 32 * 4 - 4] > 248);
    assert!(first.pixels()[24 * 32 * 4 - 4] < 5);
    for bad in [&[0, 20, 0, 25][..], &[0, 19, 0, 26], &[255; 4]] {
        assert!(decoder.decode(4, &[bad, BLUE].concat()).is_err());
    }
    let mut full = Decoder::new(false, false)?;
    full.decode(1, RED)?;
    assert!(full.decode(4, &patch).is_err());
    assert!(full.decode(2, IDR).is_err());
    assert!(full.decode(3, b"{}").is_err());
    assert!(full.decode(1, &[0; 20]).is_err());
    let mut giant = RED.to_vec();
    let offset = giant
        .windows(2)
        .position(|bytes| bytes == [255, 192])
        .unwrap();
    giant[offset + 5..offset + 9].fill(255);
    assert!(full.decode(1, &giant).is_err());
    Ok(())
}

#[test]
#[ignore = "requires pinned FFmpeg DLLs beside the test executable in codecs"]
fn h264_packet_order_and_cross_codec_region() -> io::Result<()> {
    rd_video::check_runtime()?;
    let mut decoder = Decoder::new(true, true)?;
    assert!(h264_available());
    let first = decoder.decode(2, IDR)?.unwrap();
    assert_eq!((first.width, first.height), (62, 34));
    assert!(first.pixels()[2] > 240);
    let next = decoder.decode(2, DELTA)?.unwrap();
    assert!(next.pixels()[0] > 240);
    assert!(next.pixels()[61 * 4 + 2] > 240);
    let patch = [&[0, 45, 0, 0][..], BLUE].concat();
    let patched = decoder.decode(4, &patch)?.unwrap();
    assert!(patched.pixels()[45 * 4] > 240);
    assert!(next.pixels()[45 * 4 + 2] > 240);
    assert!(first.pixels()[2] > 240);
    Ok(())
}

#[test]
fn offscreen_viewer_clips_margins_and_clears_the_old_user() -> io::Result<()> {
    let mut decoder = Decoder::new(false, false)?;
    let image = decoder.decode(1, RED)?.unwrap();
    let mut cursor = Cursor::default();
    cursor.set_geometry([-240, 0, 240, 320]);
    cursor.update(Some(CursorPosition {
        x: -180,
        y: 80,
        name: "Test".into(),
        visible: true,
        ..Default::default()
    }));
    assert!(cursor.visual_changed());
    assert!(!cursor.visual_changed());
    // SAFETY: this test uses only an independent 160x128 memory DIB and never
    // captures or accesses a live desktop, application window or input device.
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        assert!(!dc.is_null());
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = 160;
        info.bmiHeader.biHeight = -128;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut null_mut(), null_mut(), 0);
        assert!(!bitmap.is_null());
        let old = SelectObject(dc, bitmap);
        let rect = [0, 0, 160, 128];
        paint(dc, rect, Some(&image), 96, None, 0xd3d8dc)?;
        assert!(GetPixel(dc, 80, 64) & 255 > 245);
        assert!(GetPixel(dc, 5, 64) & 255 < 220);
        paint(dc, rect, Some(&image), 96, Some(&cursor), 0xd3d8dc)?;
        assert_eq!(GetPixel(dc, 61, 43), 0xeb6325);
        paint(dc, [16, 16, 112, 80], None, 96, None, 0xd3d8dc)?;
        assert_eq!(GetPixel(dc, 80, 64), 0);
        assert_ne!(GetPixel(dc, 5, 64), 0);
        SelectObject(dc, old);
        DeleteObject(bitmap);
        DeleteDC(dc);
    }
    Ok(())
}
