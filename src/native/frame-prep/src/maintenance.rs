//! One process-bound broker lease per receiver. The host serializes these
//! transitions and owns the OS pipe, cancellation token and reply strings.
#[path = "../../support-service/src/admin.rs"]
mod admin;

#[repr(C)]
#[derive(Default)]
pub struct Lease {
    generation: u64,
    phase: u32,
    broker: u32,
    provisioned: u32,
}

const CHECKING: u32 = 1;
const OPENING: u32 = 2;
const READY: u32 = 3;
const DISABLED: u32 = 4;
const DENIED: u32 = 5;
const ENDED: u32 = 6;
const FAILED: u32 = 7;
const CLOSED: u32 = 8;

const ENABLE: u32 = 1;
const DISABLE: u32 = 2;
const BEGIN: u32 = 3;
const OPENED: u32 = 4;
const ERROR: u32 = 5;
const RESET: u32 = 6;
const DISPOSE: u32 = 7;
const CANCEL: u32 = 8;

const ADMIN: u32 = 1;
const CONNECTED: u32 = 2;

// Returns zero for redundant events and late completions. A successful open
// must belong to this particular attempt, even after disable then re-enable.
#[unsafe(no_mangle)]
pub extern "system" fn rd_maintenance_step(
    lease: &mut Lease,
    event: u32,
    attempt: u64,
    facts: u32,
) -> i32 {
    if lease.phase == CLOSED {
        return 0;
    }
    let pending = lease.phase == OPENING && lease.generation == attempt;
    let phase = match event {
        ENABLE if !matches!(lease.phase, OPENING | READY) => CHECKING,
        DISABLE => DISABLED,
        BEGIN if lease.phase == DISABLED => return 0,
        BEGIN if facts & ADMIN == 0 => DENIED,
        BEGIN if lease.phase == READY && facts & CONNECTED != 0 => return 0,
        BEGIN => OPENING,
        OPENED if pending && facts == (ADMIN | CONNECTED) => READY,
        OPENED if pending => DENIED,
        ERROR if pending => FAILED,
        CANCEL if pending => ENDED,
        RESET if lease.phase != DISABLED => ENDED,
        DISPOSE => CLOSED,
        _ => return 0,
    };
    if phase == OPENING {
        lease.generation = lease.generation.wrapping_add(1);
    }
    if matches!(phase, READY | DENIED | CLOSED) {
        lease.broker = u32::from(phase == READY);
        lease.provisioned = 1;
    }
    lease.phase = phase;
    1
}

// Receiver-side policy only. The caller has already checked private access,
// current pairing and a ready, connected session. Never trust a controller's
// account or use SYSTEM membership as evidence about the signed-in user.
#[unsafe(no_mangle)]
pub extern "system" fn rd_maintenance_scope(
    worker: i32,
    presence: i32,
    shared: i32,
    receiver_admin: i32,
) -> i32 {
    i32::from(matches!(
        (worker, presence, shared, receiver_admin),
        (0, _, _, 1) | (1, 1, 1, 1)
    ))
}

// Input readiness describes the ordinary interactive desktop only. It never
// depends on a maintenance lease or permits privileged input.
#[unsafe(no_mangle)]
pub extern "system" fn rd_maintenance_status(
    enabled: i32,
    receiver_admin: i32,
    worker: i32,
    desktop: i32,
) -> i32 {
    match (enabled, receiver_admin, worker, desktop) {
        (0, _, _, _) => 0,
        (1, 1, 0, 1) => 1,
        (1, 1, _, _) => 0,
        _ => -1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_reply_cannot_reopen_a_revoked_or_replaced_lease() {
        let mut lease = Lease::default();
        let both = ADMIN | CONNECTED;
        for event in [RESET, DISABLE, CANCEL, ERROR, DISPOSE] {
            rd_maintenance_step(&mut lease, BEGIN, 0, ADMIN);
            let old = lease.generation;
            rd_maintenance_step(&mut lease, event, old, 0);
            assert_eq!(rd_maintenance_step(&mut lease, OPENED, old, both), 0);
            rd_maintenance_step(&mut lease, ENABLE, 0, 0);
            rd_maintenance_step(&mut lease, BEGIN, 0, ADMIN);
            assert_eq!(rd_maintenance_step(&mut lease, OPENED, old, both), 0);
            assert_eq!(rd_maintenance_step(&mut lease, ERROR, old, 0), 0);
        }
        assert_eq!(lease.phase, CLOSED);
    }

    #[test]
    fn lease_and_interactive_readiness_require_separate_evidence() {
        let mut lease = Lease::default();
        rd_maintenance_step(&mut lease, BEGIN, 0, ADMIN);
        rd_maintenance_step(&mut lease, OPENED, 1, CONNECTED);
        assert_eq!(lease.phase, DENIED);
        rd_maintenance_step(&mut lease, BEGIN, 0, ADMIN);
        rd_maintenance_step(&mut lease, OPENED, 2, ADMIN | CONNECTED);
        assert_eq!(lease.phase, READY);
        assert_eq!(
            rd_maintenance_step(&mut lease, BEGIN, 0, ADMIN | CONNECTED),
            0
        );
        rd_maintenance_step(&mut lease, BEGIN, 0, CONNECTED);
        assert_eq!(lease.phase, DENIED);
        assert_eq!(rd_maintenance_status(1, 0, 0, 1), -1);
        assert_eq!(rd_maintenance_status(1, 1, 0, 1), 1);
        assert_eq!(rd_maintenance_status(1, 1, 1, 1), 0);
        assert_eq!(rd_maintenance_status(0, 1, 0, 1), 0);
    }

    #[test]
    fn service_requires_both_consent_and_the_receiver_admin() {
        for facts in 0..16 {
            let worker = facts & 1;
            let presence = (facts >> 1) & 1;
            let shared = (facts >> 2) & 1;
            let admin = (facts >> 3) & 1;
            assert_eq!(
                rd_maintenance_scope(worker, presence, shared, admin) == 1,
                admin == 1 && (worker == 0 || presence == 1 && shared == 1)
            );
        }
    }
}
