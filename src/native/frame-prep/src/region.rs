use crate::{Rows, equal, rd_frame_copy};

/// Update the caller's packed per-stream baseline. Return 0 for a full frame,
/// 1 for no change, 2 for a clipped 16-pixel-aligned [x,y,width,height] patch,
/// or -1 for invalid arguments. A full frame also establishes the next baseline.
///
/// # Safety
/// The locked source supplies height rows of width * 4 initialized bytes.
/// Previous is a distinct, writable array of count BGRA pixels, initialized on
/// comparison. Bounds points to four writable i32s disjoint from both buffers.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_frame_jpeg_region(
    source: *const u8,
    stride: i32,
    width: i32,
    height: i32,
    previous: *mut u8,
    count: i32,
    compare: i32,
    bounds: *mut [i32; 4],
) -> i32 {
    if width.checked_mul(height) != Some(count) || !matches!(compare, 0 | 1) {
        return -1;
    }
    let Some(pitch) = width.checked_mul(4) else {
        return -1;
    };
    let (Some(rows), Some(old), Some(rect)) = (
        Rows::new(source, stride, width, height),
        Rows::new(previous, pitch, width, height),
        Rows::new(bounds.cast(), 16, 4, 1),
    ) else {
        return -1;
    };
    if rows.overlaps(&old) || rows.overlaps(&rect) || old.overlaps(&rect) {
        return -1;
    }
    if compare == 0 {
        // Same layout validation as above, including the bottom-up source.
        return match unsafe { rd_frame_copy(source, stride, previous, pitch, width, height) } {
            1 => 0,
            _ => -1,
        };
    }
    // SAFETY: compare==1 guarantees initialized, exclusive baseline bytes.
    let baseline = unsafe { std::slice::from_raw_parts_mut(previous, old.end - old.low) };
    let (mut left, mut right) = (rows.bytes, 0);
    let (mut top, mut bottom) = (rows.height, 0);
    const TILE: usize = 16 * 4;
    for (y, prior) in baseline.chunks_exact_mut(rows.bytes).enumerate() {
        let row = unsafe { rows.row(y) };
        if equal(row, prior) {
            continue;
        }
        // Only tiles outside the current bounds can expand the patch.
        // Comparing BGRA byte blocks includes alpha and skips source padding.
        if let Some(i) = row[..left]
            .chunks(TILE)
            .zip(prior[..left].chunks(TILE))
            .position(|(a, b)| a != b)
        {
            left = i * TILE;
        }
        if let Some(i) = row[right..]
            .chunks(TILE)
            .zip(prior[right..].chunks(TILE))
            .rposition(|(a, b)| a != b)
        {
            right = (right + (i + 1) * TILE).min(rows.bytes);
        }
        top = top.min(y & !15);
        bottom = ((y + 16) & !15).min(rows.height);
        prior.copy_from_slice(row);
    }
    if bottom == 0 {
        return 1;
    }
    let (w, h) = ((right - left) / 4, bottom - top);
    if w * h > count as usize / 2 {
        return 0;
    }
    unsafe { bounds.write_unaligned([(left / 4) as i32, top as i32, w as i32, h as i32]) };
    2
}
