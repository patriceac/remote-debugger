use crate::Rows;
use sha2::{Digest, Sha256};

/// # Safety
/// The header and locked BGRA rows stay readable for this call. The distinct
/// output buffer must hold the 32-byte digest.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_frame_fingerprint(
    source: *const u8,
    stride: i32,
    width: i32,
    height: i32,
    header: *const u8,
    len: i32,
    output: *mut [u8; 32],
) -> i32 {
    let Some(rows) = Rows::new(source, stride, width, height) else {
        return -1;
    };
    if header.is_null() || len <= 0 || output.is_null() {
        return -1;
    }
    let mut hash = Sha256::new();
    unsafe {
        hash.update(std::slice::from_raw_parts(header, len as usize));
        // The Windows fingerprint uses increasing physical addresses for
        // either stride sign. Never include a row's alignment padding.
        if rows.packed() {
            hash.update(std::slice::from_raw_parts(
                rows.lowest_row(),
                rows.end - rows.low,
            ));
        } else {
            for y in 0..rows.height {
                hash.update(rows.row(if stride < 0 { rows.height - 1 - y } else { y }));
            }
        }
        output.write(hash.finalize().into());
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_dotnet_for_utf8_header_padded_and_bottom_up_rows() {
        let header = "écran|-7|3|5|4".as_bytes();
        let packed = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let padded = [
            1u8, 2, 3, 4, 5, 6, 7, 8, 99, 99, 99, 99, 9, 10, 11, 12, 13, 14, 15, 16,
        ];
        for (pixels, stride) in [
            (&packed[..], 8i32),
            (&packed[..], -8),
            (&padded[..], 12),
            (&padded[..], -12),
        ] {
            let src = pixels.as_ptr().wrapping_add((-stride).max(0) as usize);
            let mut out = [0; 32];
            let result = unsafe {
                rd_frame_fingerprint(
                    src,
                    stride,
                    2,
                    2,
                    header.as_ptr(),
                    header.len() as i32,
                    &mut out,
                )
            };
            assert_eq!(result, 1);
            assert_eq!(
                out.map(|b| format!("{b:02X}")).concat(),
                "12E4DD4FFCB112776C27686E9B77D00C432A83571542EEC09230D76C73773C74"
            );
        }
    }
}
