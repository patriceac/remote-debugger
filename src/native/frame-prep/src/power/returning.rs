//! Authorization for the post-reboot handshake. Only digests cross this ABI.
//! The caller holds the session lock until a successful acknowledgement.
use p256::elliptic_curve::subtle::ConstantTimeEq;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(tag = "step", rename_all = "camelCase")]
enum Request<'a> {
    Resume {
        presented: &'a str,
        completed: Option<&'a str>,
        expected: Option<&'a str>,
        remaining: i64,
    },
    Ready {
        completed: bool,
        granted: bool,
        accepted: bool,
        worker: bool,
        desktop: bool,
    },
}

#[repr(i32)]
#[derive(Debug, PartialEq)]
enum Reply {
    Deny,
    Complete,
    Resume,
    Pending,
    Acknowledge,
}

fn matches(expected: Option<&str>, presented: &str) -> bool {
    expected.is_some_and(|s| {
        s.len() == 64
            && s.bytes().all(|c| c.is_ascii_hexdigit())
            && bool::from(s.as_bytes().ct_eq(presented.as_bytes()))
    })
}

fn decide(request: Request<'_>) -> Reply {
    match request {
        Request::Resume {
            presented,
            completed,
            expected,
            remaining,
        } => {
            if matches(completed, presented) {
                Reply::Complete
            } else if remaining > 0 && matches(expected, presented) {
                Reply::Resume
            } else {
                Reply::Deny
            }
        }
        Request::Ready {
            completed: true, ..
        } => Reply::Complete,
        Request::Ready {
            accepted: true,
            granted: true,
            worker,
            desktop,
            ..
        } => {
            if worker || !desktop {
                Reply::Pending
            } else {
                Reply::Acknowledge
            }
        }
        _ => Reply::Deny,
    }
}

/// # Safety
/// The caller lends a readable UTF-8 request buffer until this call returns.
#[unsafe(no_mangle)]
unsafe extern "system" fn rd_restart_return(input: *const u8, len: usize) -> i32 {
    if len == 0 || len > 1024 {
        return Reply::Deny as i32;
    }
    unsafe { crate::identity::bytes(input, len) }
        .and_then(|bytes| serde_json::from_slice(bytes).ok())
        .map_or(Reply::Deny, decide) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_matching_live_ticket_resumes_and_completed_retries_are_idempotent() {
        let hash = "A".repeat(64);
        let other = "B".repeat(64);
        let resume = |presented, remaining, completed| {
            decide(Request::Resume {
                presented,
                remaining,
                completed,
                expected: Some(&hash),
            })
        };
        assert_eq!(resume(&hash, 1, None), Reply::Resume);
        assert_eq!(resume(&hash, 0, None), Reply::Deny);
        assert_eq!(resume(&other, 1, None), Reply::Deny);
        assert_eq!(resume(&hash, 0, Some(&hash)), Reply::Complete);
    }

    #[test]
    fn acknowledgement_requires_an_accepted_grant_and_an_active_user_desktop() {
        let ready = |granted, accepted, worker, desktop| {
            decide(Request::Ready {
                completed: false,
                granted,
                accepted,
                worker,
                desktop,
            })
        };
        assert_eq!(ready(false, true, false, true), Reply::Deny);
        assert_eq!(ready(true, false, false, true), Reply::Deny);
        assert_eq!(ready(true, true, true, true), Reply::Pending);
        assert_eq!(ready(true, true, false, false), Reply::Pending);
        assert_eq!(ready(true, true, false, true), Reply::Acknowledge);
    }
}
