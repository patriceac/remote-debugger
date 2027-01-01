//! A single restart of the current interactive PC. The approval is scoped to
//! the active support grant and is discarded on any grant replacement.
use super::*;

pub(super) struct Approval {
    nonce: String,
    issued: Instant,
}

fn consume(slot: &mut Option<Approval>, args: &Value, now: Instant) -> io::Result<()> {
    let approval = slot.take().ok_or(DENIED)?;
    let elapsed = now.checked_duration_since(approval.issued).ok_or(DENIED)?;
    if elapsed < Duration::from_secs(10)
        || elapsed >= Duration::from_secs(120)
        || args != &json!({"confirmation":approval.nonce})
    {
        return Err(DENIED.into());
    }
    Ok(())
}

impl Live {
    pub(super) fn restart_request(
        &self,
        started: i64,
        op: &str,
        args: &Value,
        current: impl Fn() -> bool,
    ) -> io::Result<Value> {
        if !current() || !rd_support_service::interactive_admin() || rd_desktop::windows_ending() {
            return Err(DENIED.into());
        }
        let mut state = self.state();
        if state.session.started != started
            || !state.session.matched
            || state.session.phase(self.now()) != Phase::Connected
        {
            return Err(DENIED.into());
        }
        let grant = state.grant.as_mut().ok_or(DENIED)?;
        if grant.controller.is_none() || grant.peer.mobile().is_some() {
            return Err(DENIED.into());
        }
        match op {
            "power.preflight" if *args == json!({}) => {
                let nonce = rd_desktop_cli::request_id()?;
                let machine = rd_local_api::machine_name()?;
                grant.restart = Some(Approval {
                    nonce: nonce.clone(),
                    issued: Instant::now(),
                });
                Ok(json!({"machine":machine,"restartConfirmation":nonce}))
            }
            "power.restartConfirmed" => {
                consume(&mut grant.restart, args, Instant::now())?;
                drop(state);
                if !current() || !rd_support_service::interactive_admin() {
                    return Err(DENIED.into());
                }
                request_windows_restart()?;
                Ok(json!({"restartRequested":true}))
            }
            _ => Err(INVALID.into()),
        }
    }
}

// Use the signed-in user's ordinary Windows shutdown rights. No command
// string, forced application closure, alternate account or saved login.
#[cfg(not(test))]
fn request_windows_restart() -> io::Result<()> {
    use std::{
        ffi::OsString,
        os::windows::{ffi::OsStringExt, process::CommandExt},
        process::Command,
    };
    use windows_sys::Win32::System::{
        SystemInformation::GetSystemDirectoryW, Threading::CREATE_NO_WINDOW,
    };
    let mut buffer = [0u16; 512];
    let n = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if n == 0 || n >= buffer.len() {
        return Err(INVALID.into());
    }
    let system = PathBuf::from(OsString::from_wide(&buffer[..n]));
    let status = Command::new(system.join("shutdown.exe"))
        .current_dir(system)
        .args(["/r", "/t", "0"])
        .creation_flags(CREATE_NO_WINDOW)
        .status()?;
    if !status.success() {
        return Err(io::Error::other("Windows declined the restart."));
    }
    Ok(())
}

#[cfg(test)]
fn request_windows_restart() -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[test]
fn restart_is_bound_to_a_single_unexpired_confirmation_and_no_other_arguments() {
    use crate::receiver::operation::{Handler, classify};
    let now = Instant::now();
    let approval = || {
        Some(Approval {
            nonce: "first".into(),
            issued: now,
        })
    };
    let after = now + Duration::from_secs(10);
    let args = json!({"confirmation":"first"});
    let mut slot = approval();
    assert_eq!(classify("power.restartConfirmed"), Handler::Restart);
    assert!(!Handler::Restart.screen_scope());
    assert!(consume(&mut slot, &args, after).is_ok());
    assert!(consume(&mut slot, &args, after).is_err());
    assert!(consume(&mut approval(), &args, now).is_err());
    assert!(consume(&mut approval(), &args, after - Duration::from_millis(1)).is_err());
    assert!(consume(&mut approval(), &args, now + Duration::from_secs(120)).is_err());
    for data in [
        json!({"confirmation":"second"}),
        json!({"confirmation":"first","action":"shutdown"}),
        json!({"confirmation":"first","oneTimeLogin":true}),
    ] {
        let mut slot = approval();
        assert!(consume(&mut slot, &data, after).is_err());
        assert!(slot.is_none());
    }
}
