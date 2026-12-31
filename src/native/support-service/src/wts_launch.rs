//! Fixed, installed desktop image. No caller-supplied executable or shell.
use crate::user_context::folder;
use serde::Deserialize;
use std::{
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER},
    Security::*,
    System::{
        Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
        Threading::*,
    },
    UI::Shell::FOLDERID_ProgramFiles,
};

pub(crate) fn product() -> io::Result<PathBuf> {
    Ok(folder(&FOLDERID_ProgramFiles)?.join("RemoteDebugger"))
}

pub(crate) fn denied() -> io::Error {
    io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32)
}

fn argument(line: &mut String, text: &str) {
    // Windows argv rules: double a run of slashes only at a quote or the
    // closing delimiter. Empty and whitespace-only arguments remain distinct.
    line.push_str(" \"");
    let mut slashes = 0;
    for ch in text.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        let count = if ch == '"' { slashes * 2 + 1 } else { slashes };
        line.extend(std::iter::repeat_n('\\', count));
        slashes = 0;
        line.push(ch);
    }
    line.extend(std::iter::repeat_n('\\', slashes * 2));
    line.push('"');
}

pub(crate) fn duplicate(token: &OwnedHandle) -> io::Result<OwnedHandle> {
    let mut raw = null_mut();
    unsafe {
        if DuplicateTokenEx(
            token.as_raw_handle(),
            TOKEN_ALL_ACCESS,
            null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut raw,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(raw))
    }
}

pub(crate) fn start(
    token: &OwnedHandle,
    args: &[&str],
    working: &Path,
) -> io::Result<(i32, OwnedHandle)> {
    let image = product()?.join("RemoteDebugger.exe");
    rd_update_job::durable::safe(&image)?;
    let mut command = format!("\"{}\"", image.to_str().ok_or_else(denied)?);
    for arg in args {
        if arg.contains('\0') {
            return Err(denied());
        }
        argument(&mut command, arg);
    }
    let mut command: Vec<u16> = command.encode_utf16().chain([0]).collect();
    if command.len() > 32767
        || !working.is_absolute()
        || working.as_os_str().encode_wide().any(|c| c == 0)
    {
        return Err(denied());
    }
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let mut desktop = wide(Path::new(r"winsta0\default"));
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        lpDesktop: desktop.as_mut_ptr(),
        ..Default::default()
    };
    let mut env = null_mut();
    let mut info = PROCESS_INFORMATION::default();
    // The verified image is held by the service caller. Always use the user's
    // own environment, with no inherited handles or service environment.
    unsafe {
        if CreateEnvironmentBlock(&mut env, token.as_raw_handle(), 0) == 0 {
            return Err(io::Error::last_os_error());
        }
        let failed = CreateProcessAsUserW(
            token.as_raw_handle(),
            wide(&image).as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_UNICODE_ENVIRONMENT,
            env,
            wide(working).as_ptr(),
            &startup,
            &mut info,
        ) == 0;
        let error = failed.then(io::Error::last_os_error);
        DestroyEnvironmentBlock(env);
        if let Some(error) = error {
            return Err(error);
        }
        drop(OwnedHandle::from_raw_handle(info.hThread));
        let process = OwnedHandle::from_raw_handle(info.hProcess);
        let id = i32::try_from(info.dwProcessId).map_err(|_| io::ErrorKind::InvalidData)?;
        Ok((id, process))
    }
}

pub(crate) fn hex_id(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn update_args<'a>(args: &'a [&'a str]) -> Option<&'a [&'a str]> {
    let args = match args {
        [base @ .., "--update-transaction", id] if hex_id(id) => base,
        _ => args,
    };
    match args {
        [base @ .., "--resume-update", ticket]
            if (43..=512).contains(&ticket.encode_utf16().count())
                && base.iter().any(|s| s.eq_ignore_ascii_case("--agent")) =>
        {
            Some(base)
        }
        _ => None,
    }
}

fn interactive(args: &[&str]) -> bool {
    match args {
        ["--machine-startup"] | ["--startup"] => true,
        ["--startup", "--data-root", root]
        | ["--startup", "--data-root", root, "--local-request"] => Path::new(root).is_absolute(),
        ["--presence-tray" | "--share-desktop", name] => name
            .strip_prefix("RemoteDebugger.ConsoleShare.")
            .is_some_and(hex_id),
        // Only the original interactive account may relaunch an update.
        // Never reinterpret a software worker or service launch as a desktop.
        _ => update_args(args).is_some_and(|base| {
            base.len() <= 129
                && !base.iter().any(|s| {
                    matches!(
                        *s,
                        "--user-software"
                            | "--unattended-agent"
                            | "--platform-service"
                            | "--resume-update"
                            | "--update-transaction"
                    )
                })
        }),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Request {
    pub session: i32,
    pub sid: String,
    pub arguments: Vec<String>,
    pub working_directory: PathBuf,
}

pub(crate) fn launch(
    data: &[u8],
    pid: &mut i32,
    run: impl FnOnce(&Request, &[&str]) -> io::Result<(i32, OwnedHandle)>,
) -> u32 {
    *pid = 0;
    let Ok(req) = serde_json::from_slice::<Request>(data) else {
        return ERROR_INVALID_PARAMETER;
    };
    if req.session <= 0 || req.arguments.len() > 133 {
        return ERROR_INVALID_PARAMETER;
    }
    let args = req.arguments.iter().map(String::as_str).collect::<Vec<_>>();
    match run(&req, &args) {
        Ok((id, _)) => {
            *pid = id;
            0
        }
        Err(e) => e.raw_os_error().unwrap_or(ERROR_ACCESS_DENIED as i32) as u32,
    }
}

/// # Safety
/// The signed host lends one bounded JSON request and a writable pid.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_console_start(data: *const u8, len: usize, pid: &mut i32) -> u32 {
    if data.is_null() || !(1..=1024 * 1024).contains(&len) {
        return ERROR_INVALID_PARAMETER;
    }
    launch(
        unsafe { std::slice::from_raw_parts(data, len) },
        pid,
        |req, args| {
            if !interactive(args) {
                return Err(denied());
            }
            let user = super::user_token(req.session, &req.sid)?;
            start(&duplicate(&user)?, args, &req.working_directory)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_desktop_modes_and_valid_update_envelopes_reach_wts() {
        let pipe = format!("RemoteDebugger.ConsoleShare.{}", "1".repeat(32));
        assert!(interactive(&["--share-desktop", &pipe]));
        assert!(interactive(&[
            "--startup",
            "--data-root",
            r"C:\Users\Me",
            "--local-request"
        ]));
        assert!(!interactive(&["--presence-tray", "other"]));
        assert!(!interactive(&["--user-software", &"a".repeat(32)]));
        assert!(!interactive(&["--unattended-agent"]));
        let grant = "A".repeat(64);
        assert!(interactive(&[
            "--startup",
            "--agent",
            "--resume-update",
            &grant
        ]));
        assert!(!interactive(&[
            "--agent",
            "--resume-update",
            &grant,
            "--update-transaction",
            "bad"
        ]));
        let mut line = String::new();
        for arg in ["", r#"a\"b"#, r"C:\My Files\"] {
            argument(&mut line, arg);
        }
        assert_eq!(line, r#" "" "a\\\"b" "C:\My Files\\""#);
    }
}
