//! One table per active UDP socket. The host generates random challenges
//! and checks signatures. A bad proof cannot consume the sender's nonce.
use std::collections::HashMap;

type Nonce = [u16; 64];
#[derive(Default)]
pub struct Challenges(HashMap<u64, (Nonce, i64)>);

const CAN_ISSUE: i32 = 0;
const ISSUE: i32 = 1;
const PENDING: i32 = 2;
const MATCHES: i32 = 3;
const CONSUME: i32 = 4;

impl Challenges {
    fn step(&mut self, op: i32, source: u64, now: i64, nonce: Option<&Nonce>) -> bool {
        match op {
            CAN_ISSUE => {
                self.0.retain(|_, (_, expiry)| *expiry >= now);
                self.0.len() < 128
            }
            ISSUE if self.0.len() < 128 => {
                let Some(nonce) = nonce else { return false };
                self.0
                    .insert(source, (*nonce, now.saturating_add(10 * super::SECOND)));
                true
            }
            PENDING => self
                .0
                .get(&source)
                .is_some_and(|(_, expiry)| *expiry >= now),
            MATCHES | CONSUME => {
                if !self
                    .0
                    .get(&source)
                    .is_some_and(|(issued, expiry)| *expiry >= now && Some(issued) == nonce)
                {
                    return false;
                }
                if op == CONSUME {
                    self.0.remove(&source);
                }
                true
            }
            _ => false,
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_discovery_open() -> *mut Challenges {
    Box::into_raw(Box::default())
}

/// # Safety
/// The single receive loop lends its live table and, when supplied, a
/// UTF-16 string with the given length. No pointer is retained.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_discovery_step(
    table: &mut Challenges,
    op: i32,
    source: u64,
    now: i64,
    text: *const u16,
    len: i32,
) -> i32 {
    let nonce = if len == 64 && !text.is_null() {
        Some(unsafe { &*text.cast::<Nonce>() })
    } else {
        None
    };
    i32::from(table.step(op, source, now, nonce))
}

/// # Safety
/// The socket's SafeHandle releases this table exactly once after its last use.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_discovery_close(table: *mut Challenges) {
    if !table.is_null() {
        drop(unsafe { Box::from_raw(table) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_bound_and_single_use_only_after_proof() {
        let mut table = Challenges::default();
        let nonce = [65; 64];
        let end = 10 * super::super::SECOND;
        assert!(table.step(ISSUE, 1, 0, Some(&nonce)));
        assert!(!table.step(MATCHES, 2, 0, Some(&nonce)));
        assert!(!table.step(CONSUME, 1, 0, Some(&[97; 64])));
        assert!(table.step(MATCHES, 1, end, Some(&nonce)));
        assert!(table.step(CONSUME, 1, end, Some(&nonce)));
        assert!(!table.step(CONSUME, 1, end, Some(&nonce)));
        for source in 0..128 {
            assert!(table.step(ISSUE, source, 0, Some(&nonce)));
        }
        assert!(!table.step(CAN_ISSUE, 0, end, None));
        assert!(!table.step(ISSUE, 0, end, Some(&nonce)));
        assert!(!table.step(PENDING, 0, end + 1, None));
        assert!(table.step(CAN_ISSUE, 0, end + 1, None));
    }
}
