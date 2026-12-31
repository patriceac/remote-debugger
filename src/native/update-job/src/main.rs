#![windows_subsystem = "windows"]
mod control;
mod feed;
#[cfg(test)]
mod fixture;
use rd_update_job::{identity, journal, legacy, security, service, storage};
mod installer;
mod maintenance;
mod poll;
use control::Stop;
use feed::Feed;
use installer::Installer;
use rd_update_job::{Publisher, verify_pinned};
use std::process::ExitCode;
use storage::Paths;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, PROCESS_MODE_BACKGROUND_BEGIN, SetPriorityClass,
};

fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.as_ref().encode_wide().chain([0]).collect()
}

use std::io;

fn checked(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn require(valid: bool) -> io::Result<()> {
    valid
        .then_some(())
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

fn error_kind(error: &io::Error) -> &'static str {
    if feed::http_error(error).is_some() {
        return "HttpRequestException";
    }
    match error.kind() {
        io::ErrorKind::InvalidData => "InvalidDataException",
        io::ErrorKind::PermissionDenied => "UnauthorizedAccessException",
        io::ErrorKind::NotFound => "FileNotFoundException",
        io::ErrorKind::TimedOut => "TimeoutException",
        _ => "IOException",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Recover,
    Check,
    CheckRecovered,
    Maintenance,
}

impl Action {
    fn parse(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<Self> {
        let action = match args.next()?.to_str()? {
            "recover" => Self::Recover,
            "check" => Self::Check,
            "check-recovered" => Self::CheckRecovered,
            "maintenance" => Self::Maintenance,
            _ => return None,
        };
        args.next().is_none().then_some(action)
    }
}

fn run(paths: &Paths, action: Action, stop: &Stop) -> io::Result<u8> {
    let publisher = Publisher::inspect(&paths.install.join("RemoteDebugger.Updater.exe"))?;
    verify_pinned(&std::env::current_exe()?, publisher.fingerprint())?;
    let installer = Installer {
        paths,
        pin: publisher.fingerprint(),
    };
    // A corrupted decision cannot block a separately signed forward repair.
    let maintenance = action == Action::Maintenance;
    let restored = !maintenance && installer.recover()?;
    let identity = poll::identity(paths, maintenance)?;
    if action == Action::Recover {
        return Ok(if restored { 10 } else { 0 });
    }
    if !paths.allowed(identity.fingerprint())? {
        return Ok(12);
    }
    let feed = Feed::open(&identity, &publisher, stop)?;
    if maintenance {
        return Ok(if maintenance::poll(&feed, &installer)? {
            11
        } else {
            0
        });
    }
    poll::check(
        &feed,
        &installer,
        restored || action == Action::CheckRecovered,
    )?;
    Ok(0)
}

fn main() -> ExitCode {
    let Some(action) = Action::parse(std::env::args_os().skip(1)) else {
        return ExitCode::FAILURE;
    };
    if security::require_system().is_err() {
        return ExitCode::FAILURE;
    }
    let Ok(paths) = Paths::installed() else {
        return ExitCode::FAILURE;
    };
    let Ok(stop) = Stop::parent_pipe() else {
        return ExitCode::FAILURE;
    };
    unsafe {
        SetPriorityClass(GetCurrentProcess(), PROCESS_MODE_BACKGROUND_BEGIN);
    }
    match run(&paths, action, &stop) {
        Ok(code) => ExitCode::from(code),
        Err(e) if e.kind() == io::ErrorKind::Interrupted && stop.check().is_err() => {
            ExitCode::FAILURE
        }
        Err(e) => {
            let file = if action == Action::Maintenance {
                "maintenance-error.json"
            } else {
                "error.json"
            };
            let code = feed::http_error(&e).and_then(|http| http.code);
            let hresult = e.raw_os_error().map(|n| {
                if n > 0 {
                    (0x80070000u32 | (n as u32 & 0xffff)) as i32
                } else {
                    n
                }
            });
            let report = serde_json::json!({"at":OffsetDateTime::now_utc().format(&Rfc3339).ok(),
                "error":error_kind(&e),"code":code,"hResult":hresult});
            if storage::write(&paths.install.join(file), &report).is_ok() {
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn command_surface_accepts_only_the_existing_four_verbs() {
        let parse = |args: &[&str]| Action::parse(args.iter().map(std::ffi::OsString::from));
        for action in ["check", "recover", "check-recovered", "maintenance"] {
            assert!(parse(&[action]).is_some());
        }
        for args in [
            &[][..],
            &["repair"],
            &["rollback"],
            &["check", "file.exe"],
            &["maintenance", "--url"],
        ] {
            assert_eq!(parse(args), None);
        }
    }
}
