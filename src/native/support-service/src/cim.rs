//! Fixed, read-only local queries. Callers must use short ASCII replies.
use std::{
    ffi::OsString,
    io::Read,
    os::windows::{ffi::OsStringExt, io::AsRawHandle, process::CommandExt},
    path::PathBuf,
    process::{Command, Stdio},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::WAIT_OBJECT_0,
    System::{
        Pipes::PeekNamedPipe,
        SystemInformation::GetSystemDirectoryW,
        Threading::{CREATE_NO_WINDOW, WaitForSingleObject},
    },
};

pub(crate) fn query(script: &'static str) -> Option<String> {
    let mut system = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(system.as_mut_ptr(), system.len() as u32) } as usize;
    if len == 0 || len >= system.len() {
        return None;
    }
    let shell = PathBuf::from(OsString::from_wide(&system[..len]))
        .join(r"WindowsPowerShell\v1.0\powershell.exe");
    let mut child = Command::new(shell)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    if unsafe { WaitForSingleObject(child.as_raw_handle(), 20_000) } != WAIT_OBJECT_0 {
        let _ = child.kill();
        return None;
    }
    if !child.try_wait().ok()??.success() {
        return None;
    }
    // Read only what the completed query wrote, without waiting on any
    // inherited pipe handle or trusting an unbounded line of output.
    let mut pipe = child.stdout.take()?;
    let mut available = 0;
    if unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    } == 0
        || !(1..=256).contains(&available)
    {
        return None;
    }
    let mut bytes = vec![0; available as usize];
    pipe.read_exact(&mut bytes).ok()?;
    if !bytes.is_ascii() {
        return None;
    }
    Some(std::str::from_utf8(&bytes).ok()?.trim().to_owned())
}
