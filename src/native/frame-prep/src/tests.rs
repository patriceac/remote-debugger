use super::*;
use std::{hint::black_box, time::Instant};

fn data(len: usize) -> Vec<u8> {
    let mut x = 91u32;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

// Unaligned start and independently reversible input and output rows.
fn row(y: usize, h: usize, stride: i32) -> usize {
    1 + (if stride < 0 { h - 1 - y } else { y }) * stride.unsigned_abs() as usize
}

#[test]
fn half_matches_the_managed_round_once_rule_in_both_orientations() {
    for w in [1, 3, 7, 8, 9, 15, 16, 19, 23, 31, 32, 33, 65, 1919] {
        for (src_sign, dst_sign) in [(1, 1), (-1, 1), (1, -1), (-1, -1)] {
            let h = 3;
            let src_stride = (8 * w + 12) as i32 * src_sign;
            let dst_stride = (4 * w + 3) as i32 * dst_sign;
            let source = data(2 * h * (8 * w + 12) + 2);
            let mut dest = vec![0x51; h * (4 * w + 3) + 2];
            let mut expected = dest.clone();
            for y in 0..h {
                for x in 0..w {
                    let a = row(2 * y, 2 * h, src_stride) + 8 * x;
                    let b = row(2 * y + 1, 2 * h, src_stride) + 8 * x;
                    let out = row(y, h, dst_stride) + 4 * x;
                    for c in 0..3 {
                        let sum = [a, a + 4, b, b + 4]
                            .map(|i| source[i + c] as u32)
                            .iter()
                            .sum::<u32>();
                        expected[out + c] = ((sum + 2) / 4) as u8;
                    }
                    expected[out + 3] = 255;
                }
            }
            unsafe {
                assert_eq!(
                    rd_frame_copy_half(
                        source.as_ptr().add(row(0, 2 * h, src_stride)),
                        src_stride,
                        dest.as_mut_ptr().add(row(0, h, dst_stride)),
                        dst_stride,
                        w as i32,
                        h as i32
                    ),
                    1
                );
            }
            assert_eq!(dest, expected);
        }
    }
}

#[test]
fn scans_and_copies_ignore_padding_but_distinguish_alpha_from_visible_rgb() {
    assert_eq!(has_visible_pixels(&[1, 2, 3]), None);
    for w in [1, 7, 8, 9, 31, 32, 33, 163] {
        for padding in [0, 5] {
            let pitch = w * 4 + padding;
            let mut a = vec![0xff; pitch * 3 + 2];
            let mut b = vec![0x55; pitch * 3 + 2];
            for y in 0..3 {
                let i = 1 + y * pitch;
                a[i..i + w * 4].fill(0);
            }
            unsafe {
                let src = a.as_mut_ptr().add(1);
                let dst = b.as_mut_ptr().add(1 + pitch * 2);
                let s = pitch as i32;
                let width = w as i32;
                assert_eq!(rd_frame_empty(src, s, width, 3), 1);
                *src.add(3) = 255;
                assert_eq!(rd_frame_empty(src, s, width, 3), 0);
                assert_eq!(rd_frame_visible(src, s, width, 3), 0);
                for x in 0..w {
                    *src.add(x * 4) = if x % 16 == 0 { 1 } else { 16 };
                }
                assert_eq!(rd_frame_visible(src, s, width, 3), 0);
                for channel in 0..3 {
                    for x in 0..w {
                        let tail = src.add(pitch * 2 + x * 4 + channel);
                        *tail = 17;
                        assert_eq!(rd_frame_visible(src, s, width, 3), 1);
                        *tail = 0;
                    }
                }
                assert_eq!(rd_frame_copy(src, s, dst, -s, width, 3), 1);
                assert_eq!(rd_frame_same(src, s, dst, -s, width, 3), 1);
                assert_eq!(rd_frame_visible(dst, -s, width, 3), 0);
                *dst.add(3) ^= 1;
                assert_eq!(rd_frame_same(src, s, dst, -s, width, 3), 0);
                if padding != 0 {
                    assert_eq!(*dst.add(4 * w), 0x55);
                }
            }
        }
    }
}

#[test]
fn packed_comparison_sees_every_byte_in_multiple_blocks_and_tail() {
    let input = data(260);
    let mut previous = input.clone();
    for i in 0..input.len() {
        let same = |other: &[u8]| unsafe {
            rd_frame_same(input.as_ptr(), 260, other.as_ptr(), 260, 65, 1)
        };
        assert_eq!(same(&previous), 1);
        previous[i] ^= 1;
        assert_eq!(same(&previous), 0);
        previous[i] ^= 1;
    }
}

#[test]
fn jpeg_baseline_survives_full_frames_and_clips_partial_edge_tiles() {
    let (w, h) = (65, 49);
    for pitch in [260i32, 269, -269] {
        let mut pixels = vec![0x53; 1 + h * pitch.unsigned_abs() as usize];
        let mut previous = vec![0; w * h * 4];
        let mut update = |compare, edits: &[(usize, usize, u8)]| {
            for &(x, y, alpha) in edits {
                pixels[row(y, h, pitch) + 4 * x + 3] = alpha;
            }
            // Padding changes and alpha-only pixels exercise different rules.
            if pitch != 260 {
                pixels[1 + 4 * w] ^= 1;
            }
            let mut bounds = [-1; 4];
            let result = unsafe {
                rd_frame_jpeg_region(
                    pixels.as_ptr().add(row(0, h, pitch)),
                    pitch,
                    w as i32,
                    h as i32,
                    previous.as_mut_ptr(),
                    (w * h) as i32,
                    compare,
                    &mut bounds,
                )
            };
            for y in 0..h {
                let i = row(y, h, pitch);
                assert_eq!(&pixels[i..i + 4 * w], &previous[4 * w * y..4 * w * (y + 1)]);
            }
            (result, bounds)
        };
        assert_eq!(update(0, &[]), (0, [-1; 4]));
        assert_eq!(update(1, &[(21, 3, 1), (34, 17, 2)]), (2, [16, 0, 32, 32]));
        assert_eq!(update(1, &[]), (1, [-1; 4]));
        assert_eq!(update(1, &[(0, 0, 3), (64, 48, 4)]), (0, [-1; 4]));
        assert_eq!(update(1, &[(64, 48, 5)]), (2, [64, 48, 1, 1]));
        assert_eq!(update(0, &[(2, 2, 7)]), (0, [-1; 4]));
        assert_eq!(update(1, &[]), (1, [-1; 4]));
    }
}

#[test]
fn jpeg_accepts_exactly_half_and_refuses_a_short_baseline_before_writing() {
    let mut source = [0; 32 * 16 * 4];
    let mut previous = [0; 32 * 16 * 4];
    let mut rect = [0; 4];
    source[15 * 4] = 1;
    unsafe {
        assert_eq!(
            rd_frame_jpeg_region(
                source.as_ptr(),
                128,
                32,
                16,
                previous.as_mut_ptr(),
                511,
                1,
                &mut rect
            ),
            -1
        );
        assert_eq!(previous[15 * 4], 0);
        assert_eq!(
            rd_frame_jpeg_region(
                source.as_ptr(),
                128,
                32,
                16,
                previous.as_mut_ptr(),
                512,
                1,
                &mut rect
            ),
            2
        );
    }
    assert_eq!(rect, [0, 0, 16, 16]);
}

#[test]
fn jpeg_preserves_rgbx_crop_negative_pitch_and_bilinear_scaling() {
    let (w, h) = (643usize, 365usize);
    let packed = data(w * h * 4);
    let pitch = w * 4 + 24;
    let mut bottom_up = vec![63u8; pitch * h];
    for (row, rgbx) in bottom_up
        .chunks_exact_mut(pitch)
        .rev()
        .zip(packed.chunks_exact(w * 4))
    {
        row[12..12 + rgbx.len()].copy_from_slice(rgbx);
    }
    let frame = rd_video::Frame::from_bgra(w as u32, h as u32, packed).unwrap();
    for (tw, th, quality) in [(643, 365, 101), (320, 182, -1)] {
        let expected = frame.jpeg(tw as u32, quality.clamp(30, 95) as u32).unwrap();
        let (mut packet, mut elapsed) = (ptr::null_mut(), 0.0);
        unsafe {
            let len = jpeg::rd_frame_jpeg_encode(
                bottom_up.as_ptr().add((h - 1) * pitch + 12),
                -(pitch as i32),
                w as i32,
                h as i32,
                0,
                tw,
                th,
                quality,
                &mut packet,
                &mut elapsed,
            );
            assert_eq!(len as usize, expected.len());
            assert_eq!(slice::from_raw_parts(packet, len as usize), expected);
            assert!(elapsed.is_finite() && elapsed >= 0.0);
            jpeg::rd_frame_jpeg_free(packet, len);
        }
    }
}

#[test]
fn jpeg_refuses_truncated_rows_and_oversize_packets_without_returning_a_pointer() {
    let noisy = data(2048 * 2048 * 4);
    for (stride, expected) in [(8191, -1), (8192, -2)] {
        let (mut packet, mut elapsed) = (ptr::dangling_mut(), -1.0);
        let result = unsafe {
            jpeg::rd_frame_jpeg_encode(
                noisy.as_ptr(),
                stride,
                2048,
                2048,
                0,
                2048,
                2048,
                95,
                &mut packet,
                &mut elapsed,
            )
        };
        assert_eq!(result, expected);
        assert!(packet.is_null());
        assert_eq!(elapsed, 0.0);
    }
}

#[test]
fn invalid_layouts_are_rejected_before_writing() {
    let mut bytes = [42; 64];
    let p = bytes.as_mut_ptr();
    unsafe {
        assert_eq!(rd_frame_copy_half(p, 16, p.add(8), 8, 2, 1), -1);
        assert_eq!(rd_frame_copy_half(p, 16, p.add(32), 8, i32::MAX, 1), -1);
        assert_eq!(rd_frame_copy(p, 7, p.add(32), 8, 2, 1), -1);
        assert_eq!(rd_frame_empty(p, i32::MIN, 1, 1), -1);
        assert_eq!(rd_frame_same(p, 4, ptr::null(), 4, 1, 1), -1);
        assert_eq!(rd_frame_visible(p, 4, 1, 0), -1);
    }
    assert_eq!(bytes, [42; 64]);
}

#[test]
#[ignore = "manual CPU measurement using only synthetic buffers"]
fn benchmark() {
    fn median(mut f: impl FnMut()) -> f64 {
        f();
        let mut times = [0; 21];
        for t in &mut times {
            let start = Instant::now();
            f();
            *t = start.elapsed().as_nanos();
        }
        times.sort_unstable();
        times[10] as f64 / 1e6
    }
    for (w, h) in [(1920, 1080), (3840, 2160)] {
        let pitch = w * 4;
        let input = data(pitch * h);
        let copy = input.clone();
        let dark = vec![0u8; pitch * h];
        let mut dest = vec![0u8; pitch * h / 4];
        let equal = median(|| unsafe {
            black_box(rd_frame_same(
                black_box(input.as_ptr()),
                pitch as i32,
                copy.as_ptr(),
                pitch as i32,
                w as i32,
                h as i32,
            ));
        });
        let scan = median(|| {
            black_box(has_visible_pixels(black_box(&dark)));
        });
        let half = median(|| unsafe {
            black_box(rd_frame_copy_half(
                black_box(input.as_ptr()),
                pitch as i32,
                black_box(dest.as_mut_ptr()),
                pitch as i32 / 2,
                w as i32 / 2,
                h as i32 / 2,
            ));
        });
        let fast = dest.clone();
        let scalar = median(|| unsafe {
            for (y, pair) in black_box(&input).chunks_exact(2 * pitch).enumerate() {
                half_tail(
                    &pair[..pitch],
                    &pair[pitch..],
                    black_box(dest.as_mut_ptr().add(y * pitch / 2)),
                );
            }
        });
        assert_eq!(dest, fast);
        println!(
            "{w}x{h} median ms: equal {equal:.3}, dark {scan:.3}, half {half:.3}, scalar half {scalar:.3}"
        );
    }
}
