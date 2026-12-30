//! Desktop handoff eligibility. Pipe ownership, controller identity, grant
//! hashes and live console checks stay with the Windows transport.
use super::SECOND;

#[unsafe(no_mangle)]
pub extern "system" fn rd_receiver_desktop_grant(
    generation: i64,
    remaining: i64,
    facts: u32,
) -> i32 {
    const UPDATE: u32 = 1;
    const RESTART: u32 = 2;
    const PHONE: u32 = 4;
    const SIGN_IN: u32 = 8;
    i32::from(
        generation > 0
            && (1..=35 * SECOND).contains(&remaining)
            && facts & (UPDATE | RESTART) == 0
            && facts & (PHONE | SIGN_IN) != PHONE | SIGN_IN,
    )
}

// Only adaptive, generation-bound streams may follow another desktop.
// Retrying a failed start requires its own explicit opt-in.
#[unsafe(no_mangle)]
pub extern "system" fn rd_receiver_desktop_start(generation: i64, facts: u32) -> i32 {
    const STREAM: u32 = 1;
    const AUTO: u32 = 2;
    const FOLLOW: u32 = 4;
    const RETRY: u32 = 8;
    const REQUIRED: u32 = STREAM | AUTO | FOLLOW;
    if generation <= 0 || facts & REQUIRED != REQUIRED {
        return 0;
    }
    if facts & RETRY != 0 { 3 } else { 1 }
}

// A local pipe loss may race a desktop switch. A cancelled grant or any
// write to the network commits the outcome regardless of the local error.
#[unsafe(no_mangle)]
pub extern "system" fn rd_receiver_desktop_interrupted(facts: u32) -> i32 {
    const NEGOTIATING: u32 = 1;
    const CANCELLED: u32 = 2;
    const IO: u32 = 4;
    const OP_CANCELLED: u32 = 8;
    const LOCAL_CANCELLED: u32 = 16;
    i32::from(
        facts & (NEGOTIATING | CANCELLED) == NEGOTIATING
            && (facts & IO != 0
                || facts & (OP_CANCELLED | LOCAL_CANCELLED) == OP_CANCELLED | LOCAL_CANCELLED),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_grant_has_a_short_window_and_no_phone_sign_in() {
        for remaining in [1, 35 * SECOND] {
            for flags in [0, 4, 8] {
                assert_eq!(rd_receiver_desktop_grant(1, remaining, flags), 1);
            }
        }
        for (generation, ttl, flags) in [
            (0, SECOND, 0),
            (1, 0, 0),
            (1, 35 * SECOND + 1, 0),
            (1, SECOND, 1),
            (1, SECOND, 2),
            (1, SECOND, 4 | 8),
        ] {
            assert_eq!(rd_receiver_desktop_grant(generation, ttl, flags), 0);
        }
    }

    #[test]
    fn only_a_local_loss_before_the_first_write_can_retry() {
        assert_eq!(rd_receiver_desktop_start(1, 7), 1);
        assert_eq!(rd_receiver_desktop_start(1, 15), 3);
        assert_eq!(rd_receiver_desktop_start(0, 15), 0);
        for missing in [1, 2, 4] {
            assert_eq!(rd_receiver_desktop_start(1, 15 ^ missing), 0);
        }
        for fault in [4, 8 | 16] {
            assert_eq!(rd_receiver_desktop_interrupted(1 | fault), 1);
            assert_eq!(rd_receiver_desktop_interrupted(1 | 2 | fault), 0);
            assert_eq!(rd_receiver_desktop_interrupted(fault), 0);
        }
        assert_eq!(rd_receiver_desktop_interrupted(1 | 8), 0);
    }
}
