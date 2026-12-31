//! Shared by the verified installer and signed update repair. Only the two
//! fixed registrations under the product's protected support directory apply.
use std::{
    ffi::OsString,
    io,
    os::windows::{ffi::OsStringExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::ERROR_SERVICE_EXISTS,
    System::{
        Registry::*, Services::SERVICE_WIN32_OWN_PROCESS, SystemInformation::GetSystemDirectoryW,
        Threading::CREATE_NO_WINDOW,
    },
};

fn require(valid: bool) -> io::Result<()> {
    valid
        .then_some(())
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

pub(super) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub(super) const BROKER: &str = "RemoteDebuggerSupport";
pub(super) const STANDBY: &str = "RemoteDebuggerStandby";

pub(super) fn read_key(key: &str, field: &str, flags: u32) -> io::Result<String> {
    let mut buffer = vec![0u16; 32768];
    let mut length = (buffer.len() * 2) as u32;
    let code = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(key).as_ptr(),
            wide(field).as_ptr(),
            flags,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut length,
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    require(length >= 2 && length % 2 == 0 && length as usize <= buffer.len() * 2)?;
    String::from_utf16(&buffer[..length as usize / 2 - 1])
        .map_err(|_| io::ErrorKind::InvalidData.into())
}

pub(super) fn registered(name: &str, command: &str) -> io::Result<bool> {
    let key = format!(r"SYSTEM\CurrentControlSet\Services\{name}");
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let mut kind = 0u32;
    let code = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(&key).as_ptr(),
            wide("Type").as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut kind).cast(),
            &mut 4,
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    Ok(kind == SERVICE_WIN32_OWN_PROCESS
        && read_key(&key, "ObjectName", flags)?.eq_ignore_ascii_case("LocalSystem")
        && read_key(&key, "ImagePath", flags)?.eq_ignore_ascii_case(command))
}

pub(super) fn standby(support: &Path) -> io::Result<bool> {
    let exe = support.join("RemoteDebugger.Standby.exe");
    match registered(STANDBY, &format!("\"{}\"", exe.display())) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        result => result,
    }
}

pub(super) fn command(support: &Path) -> String {
    format!(
        "\"{}\" --platform-service",
        support.join("RemoteDebugger.Support.exe").display()
    )
}

pub(super) fn sc(action: &str) -> io::Result<Command> {
    let mut buffer = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    require(len > 0 && len < buffer.len())?;
    let sc = PathBuf::from(OsString::from_wide(&buffer[..len])).join("sc.exe");
    let mut command = Command::new(&sc);
    command
        .args([action, BROKER])
        .current_dir(sc.parent().unwrap())
        .creation_flags(CREATE_NO_WINDOW);
    Ok(command)
}

/// The registered user may query/start it, never stop or reconfigure it.
pub(super) fn configure(support: &Path, sid: &str) -> io::Result<()> {
    require(valid_sid(sid))?;
    let run = |action: &str, args: &[&str]| -> io::Result<()> {
        let status = sc(action)?.args(args).output()?.status;
        require(
            status.success()
                || (action == "create" && status.code() == Some(ERROR_SERVICE_EXISTS as i32)),
        )
    };
    let mode = if standby(support)? { "demand" } else { "auto" };
    let image = command(support);
    let params = [
        "type=",
        "own",
        "binPath=",
        &image,
        "start=",
        mode,
        "obj=",
        "LocalSystem",
        "DisplayName=",
        "Remote Debugger support",
    ];
    run("create", &params)?;
    run("config", &params)?;
    run(
        "description",
        &[
            "Remote Debugger signed-out support, desktop handoff, maintenance, and transactional updates.",
        ],
    )?;
    run("sidtype", &["unrestricted"])?;
    run(
        "failure",
        &[
            "reset=",
            "86400",
            "actions=",
            "restart/5000/restart/15000//",
        ],
    )?;
    let full = "CCDCLCSWRPWPDTLOCRSDRCWDWO";
    run(
        "sdset",
        &[&format!(
            "D:(A;;{full};;;SY)(A;;{full};;;BA)(A;;CCLCRPRC;;;{})(A;;CCLC;;;IU)",
            sid
        )],
    )?;
    require(registered(BROKER, &image)?)
}

fn valid_sid(sid: &str) -> bool {
    sid.strip_prefix("S-1-").is_some_and(|tail| {
        tail.split('-')
            .all(|field| !field.is_empty() && field.bytes().all(|b| b.is_ascii_digit()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_non_numeric_sid_fields_before_building_service_acl() {
        assert!(valid_sid("S-1-5-21-1-2-3-1000"));
        for malformed in ["", "S-1-", "S-1-5--18", "S-1-5-18)(A;;GA;;;WD"] {
            assert!(!valid_sid(malformed));
        }
    }
}
