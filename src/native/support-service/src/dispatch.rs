//! Only a verified registered desktop or the exact live standby process can
//! reach the installed broker. The request supplies no authorization facts.

#[path = "admin.rs"]
mod admin;
#[cfg(test)]
use admin::admin_role;
pub use admin::interactive_admin;

macro_rules! jobs {
    ($($name:ident => $op:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Job { $($name),+, MaintenanceRefresh }

        fn resolve(name: &[u8]) -> Option<Job> {
            Some(match name { $($op => Job::$name,)+ _ => return None })
        }
        #[cfg(test)]
        const NAMES: &[&[u8]] = &[$($op),+];
    }
}

// MaintenanceRefresh is deliberately absent. It requires an open lease on this pipe.
jobs! {
    UnattendedConfigure => b"unattended.configure",
    UnattendedClaim => b"unattended.claim",
    UnattendedDesktopStatus => b"unattended.desktopStatus",
    UnattendedReleaseDesktop => b"unattended.releaseDesktop",
    UnattendedAttach => b"unattended.attach",
    MaintenanceVerifyRD => b"maintenance.verifyRD",
    MaintenanceRepairRD => b"maintenance.repairRD",
    PlatformStatus => b"platform.status",
    UpdaterCheckNow => b"updater.checkNow",
    FirewallEnsure => b"firewall.ensure",
    UpdateStatus => b"update.status",
    MaintenanceOpen => b"maintenance.open",
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Access {
    Desktop,
    Standby,
    Rejected,
}

pub(super) fn access(caller: &crate::Caller, owned: bool) -> Access {
    match (caller.sid.as_str(), caller.session, owned) {
        ("S-1-5-18", 0, true) => Access::Standby,
        ("S-1-5-18", _, _) | (_, 0, _) | (_, _, true) => Access::Rejected,
        _ => Access::Desktop,
    }
}

pub(super) fn console_admin(caller: &crate::Caller) -> bool {
    admin::console_admin(caller.session as i32, &caller.sid)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Plan {
    pub job: Job,
    pub deadline: i32,
    pub keep: bool,
}

pub(super) fn authorize(
    name: &str,
    keep: bool,
    access: Access,
) -> Result<Plan, (&'static str, &'static str)> {
    use Job::*;
    let denied = (
        "broker_identity_rejected",
        "The caller cannot perform this broker operation.",
    );
    if access == Access::Rejected {
        return Err(denied);
    }
    let job = resolve(name.as_bytes()).ok_or((
        "broker_invalid_request",
        "Unsupported privileged broker operation.",
    ))?;
    match access {
        Access::Desktop if job != UnattendedAttach => {}
        Access::Standby if matches!(job, UnattendedAttach | UpdateStatus | UpdaterCheckNow) => {}
        _ => return Err(denied),
    }
    let deadline = match job {
        PlatformStatus => 60,
        FirewallEnsure => 120,
        _ => 35,
    };
    Ok(Plan {
        job,
        deadline,
        keep,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn console_admin_requires_consistent_token_evidence() {
        for kind in 0..=4 {
            for member in 0..=1 {
                for deny in 0..=1 {
                    let active = admin_role(kind, member, deny) == 1;
                    assert_eq!(
                        active,
                        match kind {
                            1 | 2 => member == 1 && deny == 0,
                            3 => member == 0 && deny == 1,
                            _ => false,
                        }
                    );
                }
            }
        }
    }
    #[test]
    fn retired_and_unknown_requests_never_enter_a_handler() {
        for name in [
            "console.share",
            "console.forget",
            "unattended.secureAttention",
            "unattended.shutdown",
            "firewall.wan.open",
            "power.issue",
            "update.arm",
            "update.stage",
            "update.startupHealthy",
            "updater.prepare",
            "maintenance.command",
            "Platform.Status",
            "platform.status\0",
            "",
        ] {
            for origin in [Access::Desktop, Access::Standby] {
                assert_eq!(
                    authorize(name, true, origin).unwrap_err().0,
                    "broker_invalid_request"
                );
            }
        }
    }

    #[test]
    fn only_current_workers_get_their_exact_scope() {
        let mut caller = crate::Caller {
            pid: 3,
            ticks: 42,
            sid: "S-1-5-18".into(),
            session: 0,
            image: "app.exe".into(),
        };
        assert_eq!(access(&caller, true), Access::Standby);
        assert_eq!(access(&caller, false), Access::Rejected);
        caller.session = 4;
        assert_eq!(access(&caller, true), Access::Rejected);
        assert_eq!(access(&caller, false), Access::Rejected);
        caller.sid = "S-1-5-21-1".into();
        assert_eq!(access(&caller, false), Access::Desktop);
        assert_eq!(access(&caller, true), Access::Rejected);
        for &name in NAMES {
            let op = str::from_utf8(name).unwrap();
            assert!(authorize(op, false, Access::Rejected).is_err());
            assert_eq!(
                authorize(op, false, Access::Standby).is_ok(),
                matches!(
                    op,
                    "unattended.attach" | "update.status" | "updater.checkNow"
                )
            );
            assert_eq!(
                authorize(op, false, Access::Desktop).is_ok(),
                op != "unattended.attach"
            );
        }
    }
}
