//! Fixed, installed desktop image. No caller-supplied executable or shell.
use crate::user_context::folder;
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
    Foundation::ERROR_ACCESS_DENIED,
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
