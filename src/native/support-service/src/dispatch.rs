//! Exact-name dispatch for the installed broker. The request supplies only
//! the operation. All other facts come from the verified connection and host.

const MACHINE: u32 = 1;
const SIGN_IN: u32 = 2;
const CURRENT: u32 = 4;
const OWNED: u32 = 16;
const ENABLED: u32 = 32;
const SYSTEM: u32 = 64;
const MACHINE_DENIED: i32 = -1;
const SIGN_IN_DENIED: i32 = -2;
const INVALID: i32 = -3;
const INTERACTIVE_ONLY: i32 = -4;
const STALE: i32 = -5;

#[path = "admin.rs"]
mod admin;
#[cfg(test)]
use admin::rd_broker_admin_role;

macro_rules! jobs {
    ($($name:ident => $op:literal),+ $(,)?) => {
        #[repr(i32)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Job { $($name),+ }

        fn resolve(name: &[u8]) -> Option<Job> {
            Some(match name { $($op => Job::$name,)+ _ => return None })
        }
        #[cfg(test)]
        const NAMES: &[&[u8]] = &[$($op),+];
    }
}

// Order is the host ABI. The host checks the original name against the
// selected handler before calling it, including on keep-alive connections.
jobs! {
    UnattendedConfigure => b"unattended.configure",
    UnattendedClaim => b"unattended.claim",
    UnattendedDesktopStatus => b"unattended.desktopStatus",
    UnattendedReleaseDesktop => b"unattended.releaseDesktop",
    UnattendedAttach => b"unattended.attach",
    UnattendedShutdown => b"unattended.shutdown",
    ConsoleShare => b"console.share",
    ConsoleForget => b"console.forget",
    MaintenanceVerifyRD => b"maintenance.verifyRD",
    MaintenanceRepairRD => b"maintenance.repairRD",
    UnattendedSecureAttention => b"unattended.secureAttention",
    PlatformStatus => b"platform.status",
    UpdaterPrepare => b"updater.prepare",
    UpdaterEnrolled => b"updater.enrolled",
    UpdaterCheckNow => b"updater.checkNow",
    FirewallEnsure => b"firewall.ensure",
    UpdateStage => b"update.stage",
    UpdateArm => b"update.arm",
    UpdateStartupHealthy => b"update.startupHealthy",
    UpdateProbe => b"update.probe",
    UpdateRemoteHealthy => b"update.remoteHealthy",
    UpdateStatus => b"update.status",
    UpdateCancel => b"update.cancel",
    PowerAbandonRestart => b"power.abandonRestart",
    PowerPreflight => b"power.preflight",
    PowerValidateLogin => b"power.validateLogin",
    PowerIssue => b"power.issue",
    PowerCancel => b"power.cancel",
    PowerReturned => b"power.returned",
    FirewallWanOpen => b"firewall.wan.open",
    MaintenanceOpen => b"maintenance.open",
}

fn route(name: &[u8], facts: u32) -> Result<Job, i32> {
    use Job::*;
    if facts & !(MACHINE | SIGN_IN | CURRENT | OWNED | ENABLED | SYSTEM) != 0 {
        return Err(INVALID);
    }
    let machine = facts & MACHINE != 0;
    let owned = facts & OWNED != 0;
    let enabled = facts & ENABLED != 0;
    // A worker can retire between connection verification and a later frame.
    // Never reclassify a retired system process as an interactive user.
    if (machine || facts & SYSTEM != 0) && !owned {
        return Err(STALE);
    }
    let job = resolve(name).ok_or(INVALID)?;
    if machine
        && !matches!(
            job,
            MaintenanceVerifyRD
                | MaintenanceRepairRD
                | UnattendedAttach
                | UpdateStatus
                | UpdaterCheckNow
                | ConsoleShare
                | ConsoleForget
        )
    {
        return Err(MACHINE_DENIED);
    }
    if facts & SIGN_IN != 0
        && job != UnattendedAttach
        && (facts & CURRENT == 0
            || !matches!(
                job,
                UpdateStatus | UpdaterCheckNow | UnattendedSecureAttention
            ))
    {
        return Err(SIGN_IN_DENIED);
    }
    match job {
        FirewallWanOpen if owned => return Err(INTERACTIVE_ONLY),
        UnattendedShutdown | UpdaterPrepare | UpdaterEnrolled if owned => return Err(INVALID),
        ConsoleShare if !machine || !enabled => return Err(INVALID),
        ConsoleForget if !machine => return Err(INVALID),
        UpdaterCheckNow if machine && !enabled => return Err(INVALID),
        UnattendedSecureAttention | PowerAbandonRestart | UnattendedAttach if !owned => {
            return Err(STALE);
        }
        _ => {}
    }
    Ok(job)
}

pub(super) type Facts = extern "system" fn(i32) -> i32;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Plan {
    pub slot: i32,
    pub deadline: i32,
    pub keep: bool,
}

// Re-query the live, verified caller on every request. No fact comes from the
// request body. Only an authorized job may cross back to a managed handler.
pub(super) fn authorize(
    name: &str,
    keep: bool,
    read: Facts,
) -> Result<Plan, (&'static str, &'static str)> {
    use Job::*;
    let invalid = ("broker_invalid_request", "Invalid broker operation.");
    if !(1..=128).contains(&name.len()) {
        return Err(invalid);
    }
    let facts = read(i32::from(name == "unattended.attach"));
    let job = route(name.as_bytes(), facts as u32).map_err(|why| {
        let message = match why {
            MACHINE_DENIED => "Machine presence cannot perform privileged operations.",
            SIGN_IN_DENIED => "This connection is limited to Windows sign-in.",
            INTERACTIVE_ONLY => "Automatic WAN requires an interactive agent.",
            STALE => "Unrecognized unattended agent.",
            _ => return invalid,
        };
        ("broker_identity_rejected", message)
    })?;
    let deadline = match job {
        UpdateStage => 300,
        UpdateArm | PlatformStatus => 60,
        FirewallEnsure => 120,
        _ => 35,
    };
    Ok(Plan {
        slot: job as i32,
        deadline,
        keep: keep && job != UpdateArm,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const WORKER: u32 = OWNED | SYSTEM;
    #[test]
    fn console_admin_requires_consistent_token_evidence() {
        for kind in 0..=4 {
            for member in 0..=1 {
                for deny in 0..=1 {
                    let active = rd_broker_admin_role(kind, member, deny) == 1;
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
    fn host_and_service_bind_the_same_exact_names() {
        let host = include_str!("../../../RemoteDebugger/BrokerJob.cs");
        let mut lines = host.lines().map(str::trim).filter(|s| s.starts_with("(\""));
        for (index, &op) in NAMES.iter().enumerate() {
            let job = resolve(op).unwrap();
            assert_eq!(job as usize, index);
            assert_eq!(
                lines.next().unwrap(),
                format!(
                    "(\"{}\", BrokerJob.{job:?}),",
                    std::str::from_utf8(op).unwrap()
                )
            );
        }
        assert_eq!(lines.next(), None);
        for op in [
            b"console.share\0".as_slice(),
            b"Console.Share",
            b"",
            b"power",
            b"maintenance.command",
        ] {
            assert_eq!(route(op, 0), Err(INVALID));
        }
    }

    #[test]
    fn only_current_workers_get_their_exact_scope() {
        for &op in NAMES {
            assert_eq!(route(op, SYSTEM), Err(STALE));
            assert_eq!(
                route(op, WORKER | MACHINE | ENABLED).is_ok(),
                matches!(
                    op,
                    b"unattended.attach"
                        | b"update.status"
                        | b"updater.checkNow"
                        | b"console.share"
                        | b"console.forget"
                        | b"maintenance.verifyRD"
                        | b"maintenance.repairRD"
                )
            );
            assert_eq!(
                route(op, WORKER | SIGN_IN | CURRENT).is_ok(),
                matches!(
                    op,
                    b"unattended.attach"
                        | b"update.status"
                        | b"updater.checkNow"
                        | b"unattended.secureAttention"
                )
            );
            assert_eq!(
                route(op, WORKER | SIGN_IN).is_ok(),
                op == b"unattended.attach"
            );
        }
        for op in [b"console.share".as_slice(), b"updater.checkNow"] {
            assert!(route(op, WORKER | MACHINE).is_err());
        }
        assert_eq!(route(b"firewall.wan.open", WORKER), Err(INTERACTIVE_ONLY));
        assert!(route(b"console.forget", 0).is_err());
        extern "system" fn interactive(_: i32) -> i32 {
            0
        }
        extern "system" fn failed(_: i32) -> i32 {
            -1
        }
        let arm = authorize("update.arm", true, interactive).unwrap();
        assert_eq!((arm.deadline, arm.keep), (60, false));
        let stage = authorize("update.stage", true, interactive).unwrap();
        assert_eq!((stage.deadline, stage.keep), (300, true));
        assert!(authorize("update.stage", false, failed).is_err());
    }
}
