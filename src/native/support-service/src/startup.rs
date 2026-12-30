//! Post-start policy. The signed host runs one effect at a time and resumes
//! after each await. Probes are synchronous and never retained.
pub(super) type Probe = extern "system" fn(i32) -> i32;

const UPDATE: i32 = 1;
const RESTART: i32 = 2;
const POWER_JOURNAL: i32 = 3;
pub(super) const TRIAL: i32 = 4;
pub(super) const FEED: i32 = 5;
const DELIVERY: i32 = 6;
const STANDBY: i32 = 7;
pub(super) const READY: i32 = 8;
pub(super) const ENROLLED: i32 = 9;

const WAIT: i32 = 0;
const QUERY_ACCESS: i32 = 1;
const APPLICATION_ACCESS: i32 = 2;
const AFTER_COMMIT: i32 = 3;
const MIGRATE: i32 = 4;
const LISTEN: i32 = 5;
const ENROLL: i32 = 6;
const CHECK: i32 = 7;
const DONE: i32 = 8;

#[unsafe(no_mangle)]
pub extern "system" fn rd_service_busy(read: Probe) -> i32 {
    // Stop at the first blocker. A failed probe must never authorize parking.
    for fact in [
        UPDATE,
        RESTART,
        POWER_JOURNAL,
        TRIAL,
        FEED,
        DELIVERY,
        STANDBY,
    ] {
        if read(fact) != 0 {
            return 1;
        }
    }
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_service_startup(completed: i32, read: Probe) -> i32 {
    match completed {
        // The installer and the feed can both start SCM before committing.
        WAIT if read(TRIAL) != 0 || read(FEED) != 0 => WAIT,
        WAIT => QUERY_ACCESS,
        QUERY_ACCESS => APPLICATION_ACCESS,
        APPLICATION_ACCESS => AFTER_COMMIT,
        AFTER_COMMIT => MIGRATE,
        MIGRATE => LISTEN,
        LISTEN => ENROLL,
        ENROLL if read(READY) == 1 && read(ENROLLED) == 1 => CHECK,
        _ => DONE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_commit_and_only_listens_after_enrollment() {
        extern "system" fn pending(fact: i32) -> i32 {
            i32::from(fact == FEED || fact == READY)
        }
        extern "system" fn committed(fact: i32) -> i32 {
            i32::from(matches!(fact, READY | ENROLLED))
        }
        extern "system" fn unavailable(_: i32) -> i32 {
            -1
        }
        assert_eq!(rd_service_busy(unavailable), 1);
        assert_eq!(rd_service_startup(WAIT, unavailable), WAIT);
        assert_eq!(rd_service_busy(pending), 1);
        assert_eq!(rd_service_busy(committed), 0);
        assert_eq!(rd_service_startup(WAIT, pending), WAIT);
        assert_eq!(rd_service_startup(ENROLL, pending), DONE);
        for step in WAIT..DONE {
            assert_eq!(rd_service_startup(step, committed), step + 1);
        }
    }
}
