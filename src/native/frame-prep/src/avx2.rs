use std::arch::x86_64::*;

// Reduce four unaligned pairs per branch. No assumption about agreement
// between adjacent pixels, no checksum collision or skipped tail.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn equal(a: &[u8], b: &[u8]) -> bool {
    let (a, a_tail) = a.as_chunks::<128>();
    let (b, b_tail) = b.as_chunks::<128>();
    for (x, y) in a.iter().zip(b) {
        // SAFETY: the last load ends at byte 128 of each input block.
        let diff = unsafe {
            let compare = |offset| {
                _mm256_xor_si256(
                    _mm256_loadu_si256(x.as_ptr().add(offset).cast()),
                    _mm256_loadu_si256(y.as_ptr().add(offset).cast()),
                )
            };
            _mm256_or_si256(
                _mm256_or_si256(compare(0), compare(32)),
                _mm256_or_si256(compare(64), compare(96)),
            )
        };
        if _mm256_testz_si256(diff, diff) == 0 {
            return false;
        }
    }
    a.len() == b.len() && a_tail == b_tail
}

// Return the number of input bytes consumed, leaving <8 output pixels for
// the same scalar rounding rule. All loads and stores may be unaligned.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn half(top: &[u8], bottom: &[u8], out: *mut u8) -> usize {
    let order = _mm256_broadcastsi128_si256(_mm_setr_epi8(
        0, 4, 1, 5, 2, 6, 3, 7, 8, 12, 9, 13, 10, 14, 11, 15,
    ));
    let ones = _mm256_set1_epi8(1);
    let round = _mm256_set1_epi16(2);
    let alpha = _mm256_set1_epi32(0xff00_0000u32 as i32);
    let mut at = 0;
    while at + 64 <= top.len() {
        // SAFETY: both input rows have identical lengths. Every iteration
        // reads 64 bytes from each and emits 32 bytes into a half-width row.
        unsafe {
            let pairs = |line: &[u8], start| {
                let group = _mm256_loadu_si256(line.as_ptr().add(start).cast());
                _mm256_maddubs_epi16(_mm256_shuffle_epi8(group, order), ones)
            };
            let average = |start| {
                let sum = _mm256_add_epi16(pairs(top, start), pairs(bottom, start));
                _mm256_srli_epi16::<2>(_mm256_add_epi16(sum, round))
            };
            let packed = _mm256_packus_epi16(average(at), average(at + 32));
            // PACK operates separately on each 128-bit lane. Restore BGRA order.
            let pixels = _mm256_permute4x64_epi64::<0xd8>(packed);
            _mm256_storeu_si256(out.add(at / 2).cast(), _mm256_or_si256(pixels, alpha));
        }
        at += 64;
    }
    at
}

// Exactly scan all full blocks. Maxima preserve the unsigned threshold even
// when different pixels have different low bits. Alpha never exceeds 255.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn any<const VISIBLE: bool>(bytes: &[u8]) -> bool {
    let threshold = _mm256_set1_epi32(0xff10_1010u32 as i32);
    let matches = |block| {
        let bits = if VISIBLE {
            _mm256_subs_epu8(block, threshold)
        } else {
            block
        };
        _mm256_testz_si256(bits, bits) == 0
    };
    let (groups, tail) = bytes.as_chunks::<128>();
    for group in groups {
        // SAFETY: the last load ends exactly at the group's 128-byte boundary.
        let block = unsafe {
            let load = |offset| _mm256_loadu_si256(group.as_ptr().add(offset).cast());
            _mm256_max_epu8(
                _mm256_max_epu8(load(0), load(32)),
                _mm256_max_epu8(load(64), load(96)),
            )
        };
        if matches(block) {
            return true;
        }
    }
    for block in tail.as_chunks::<32>().0 {
        if matches(unsafe { _mm256_loadu_si256(block.as_ptr().cast()) }) {
            return true;
        }
    }
    false
}
