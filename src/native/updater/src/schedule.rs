use crate::{Control, Install, MINUTE};
use std::{io, time::Duration};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const SCHEDULE: &str = "next-check.json";
const INTERVAL: Duration = Duration::from_secs(12 * 3600);
const STARTUP: Duration = Duration::from_secs(600);
const RETRY_ENROLLMENT: Duration = Duration::from_secs(15);

fn deadline(raw: &[u8], now: OffsetDateTime) -> OffsetDateTime {
    serde_json::from_slice::<String>(raw)
        .ok()
        .and_then(|s| OffsetDateTime::parse(&s, &Rfc3339).ok())
        .filter(|t| *t > now && *t <= now + INTERVAL)
        .unwrap_or(now)
}

fn read_deadline(install: &Install, now: OffsetDateTime) -> io::Result<OffsetDateTime> {
    match install.read(SCHEDULE, 512) {
        Ok(raw) => Ok(deadline(&raw, now)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::InvalidData
            ) =>
        {
            Ok(now)
        }
        Err(e) => Err(e),
    }
}

fn wait_until(control: &Control, next: OffsetDateTime) -> bool {
    // Relative waits can pause during hibernation. Check wall time at least
    // once a minute without touching the service key, disk, or network.
    while !control.stopped() {
        let left = next - OffsetDateTime::now_utc();
        if control.wait(
            Duration::try_from(left).unwrap_or_default().min(MINUTE),
            true,
        ) {
            return true;
        }
        if left <= time::Duration::ZERO {
            break;
        }
    }
    false
}

fn prepare(install: &Install, control: &Control, recovered: &mut bool) -> io::Result<bool> {
    install.validate()?;
    if install.exists("removing") {
        return Ok(false);
    }
    let mut identity = install.identity();
    if install.exists("applying.json")
        || !identity
            .as_ref()
            .is_ok_and(|id| install.matches("identity.txt", id.fingerprint()))
    {
        // Journal recovery and initial identity provisioning are local. Never
        // let the startup network delay or a missing enrollment postpone them.
        *recovered |= install.job("recover", control)? == 10;
        identity = install.identity();
    }
    Ok(install.matches("enrolled.txt", identity?.fingerprint()))
}

fn next_interval(now: OffsetDateTime, due: OffsetDateTime) -> Option<OffsetDateTime> {
    // A successful early check preserves the original automatic deadline.
    (due <= now).then_some(now + INTERVAL)
}

pub fn run(install: &Install, control: &Control) {
    let startup = OffsetDateTime::now_utc() + STARTUP;
    let mut requested = false;
    let mut recovered = false;
    let mut failures = 0u32;
    while !control.stopped() {
        let enrolled = prepare(install, control, &mut recovered);
        control.set(|s| s.recovery_attempted = true);
        let result = enrolled.and_then(|ready| {
            let now = OffsetDateTime::now_utc();
            if !ready {
                return Ok(now + RETRY_ENROLLMENT);
            }
            let due = if recovered {
                now
            } else {
                read_deadline(install, now)?
            };
            if !requested && due > now {
                return Ok(due);
            }
            if !requested && now < startup {
                requested = wait_until(control, startup);
            }
            let next = next_interval(OffsetDateTime::now_utc(), due);
            let task = if recovered {
                "check-recovered"
            } else {
                "check"
            };
            if install.job(task, control)? == 12 {
                return Ok(OffsetDateTime::now_utc() + RETRY_ENROLLMENT);
            }
            recovered = false;
            if let Some(next) = next {
                let stamp = next.format(&Rfc3339).map_err(io::Error::other)?;
                install.save(SCHEDULE, &serde_json::to_vec(&stamp)?)?;
            }
            read_deadline(install, OffsetDateTime::now_utc())
        });
        let next = match result {
            Ok(next) => {
                failures = 0;
                next
            }
            Err(error) => {
                if control.stopped() {
                    break;
                }
                failures = failures.saturating_add(1);
                install.record("error.json", error);
                OffsetDateTime::now_utc() + Duration::from_secs(if failures < 3 { 20 } else { 180 })
            }
        };
        requested = wait_until(control, next) || (requested && failures > 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_deadline_survives_manual_checks_and_becomes_due_after_sleep() {
        let now = OffsetDateTime::parse("2026-01-01T12:00:00Z", &Rfc3339).unwrap();
        let saved = br#""2026-01-01T20:00:00.0000000+01:00""#;
        assert_eq!(deadline(saved, now), now + time::Duration::hours(7));
        assert_eq!(next_interval(now, deadline(saved, now)), None);
        let resumed = now + time::Duration::hours(10);
        assert_eq!(
            next_interval(resumed, deadline(saved, resumed)),
            Some(resumed + INTERVAL)
        );
        assert_eq!(deadline(b"broken", now), now);
        assert_eq!(deadline(br#""2099-01-01T00:00:00Z""#, now), now);
    }

    #[test]
    fn pending_manual_checks_coalesce_and_only_the_update_loop_consumes_them() {
        use windows_service::service::{ServiceControl, UserEventCode};
        let c = Control::default();
        let send = |code| {
            c.handle(ServiceControl::UserEvent(
                UserEventCode::from_raw(code).unwrap(),
            ))
        };
        send(129);
        assert!(!c.wait(Duration::ZERO, true));
        send(128);
        send(128);
        assert!(!c.wait(Duration::ZERO, false));
        assert!(wait_until(&c, OffsetDateTime::now_utc() + STARTUP));
        assert!(!c.wait(Duration::ZERO, true));
        c.handle(ServiceControl::Shutdown);
        assert!(c.stopped());
    }
}
