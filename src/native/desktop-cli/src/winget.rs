//! Shared, non-interactive WinGet requests for catalog search and review.
use super::label;
use crate::user_context::{folder, standard_sid};
use serde_json::{Value, json};
use std::{
    io::{self, Read},
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Child, Command, Stdio},
    ptr::null_mut,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    System::{Pipes::PeekNamedPipe, Threading::CREATE_NO_WINDOW},
    UI::Shell::FOLDERID_LocalAppData,
};

fn parse_search(output: &str) -> Vec<Value> {
    let mut lines = output.split(['\r', '\n']).filter(|s| !s.is_empty());
    let mut header = "";
    for line in &mut lines {
        if line.len() > 10 && line.bytes().all(|b| b == b'-') {
            break;
        }
        header = line;
    }
    let (Some(id), Some(version)) = (header.find("Id"), header.find("Version")) else {
        return vec![];
    };
    if id == 0 || version <= id {
        return vec![];
    }
    // WinGet pads columns in UTF-16 code units, not UTF-8 bytes.
    let id = header[..id].encode_utf16().count();
    let version = header[..version].encode_utf16().count();
    lines
        .filter_map(|line| {
            let row: Vec<_> = line.encode_utf16().collect();
            if row.len() <= version {
                return None;
            }
            let name = String::from_utf16(&row[..id]).ok()?;
            let package = String::from_utf16(&row[id..version]).ok()?;
            let rest = String::from_utf16(&row[version..]).ok()?;
            let selected = rest.split(' ').find(|v| !v.is_empty())?;
            let package = package.trim();
            let name = name.trim();
            (!name.is_empty() && label(package, 128) && label(selected, 48))
                .then(|| json!({"name":name,"id":package,"version":selected}))
        })
        .collect()
}

pub(super) fn search(query: &str, cancelled: &dyn Fn() -> bool) -> io::Result<Vec<Value>> {
    let query = query.trim();
    if !(2..=100).contains(&query.encode_utf16().count())
        || query.starts_with('-')
        || query.chars().any(char::is_control)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Enter an application name or package ID.",
        ));
    }
    let output = run(&["search", "--query", query, "--count", "30"], cancelled)?;
    Ok(parse_search(&output))
}

fn interrupted() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "The operation was canceled.")
}

// This call is the only pipe reader. Drain available bytes synchronously so
// cancellation never leaves a reader thread executing in the host DLL.
fn collect(
    child: &mut Child,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<(u32, Vec<u8>)> {
    let mut bytes = Vec::new();
    loop {
        if cancelled() || Instant::now() >= deadline {
            return Err(interrupted());
        }
        let status = child.try_wait()?;
        if let Some(out) = child.stdout.as_mut() {
            let mut available = 0u32;
            if unsafe {
                PeekNamedPipe(
                    out.as_raw_handle(),
                    null_mut(),
                    0,
                    null_mut(),
                    &mut available,
                    null_mut(),
                )
            } == 0
            {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::BrokenPipe {
                    return Err(error);
                }
                child.stdout = None;
            } else if available != 0 {
                let start = bytes.len();
                if available as usize > 1024 * 1024 - start {
                    return Err(io::Error::other("WinGet output too large."));
                }
                bytes.resize(start + available as usize, 0);
                out.read_exact(&mut bytes[start..])?;
                continue;
            }
        }
        if let Some(status) = status {
            return Ok((status.code().unwrap_or(-1) as u32, bytes));
        }
        thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn run(args: &[&str], cancelled: &dyn Fn() -> bool) -> io::Result<String> {
    let (verb, timeout) = match args.first().copied() {
        Some(verb @ ("search" | "show")) => (verb, 60),
        Some("download") => ("download", 600),
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    if cancelled() {
        return Err(interrupted());
    }
    if standard_sid().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Open Remote Debugger as a standard user.",
        ));
    }
    // Only the signed-in user's package manager alias, never PATH.
    let winget = folder(&FOLDERID_LocalAppData)?.join(r"Microsoft\WindowsApps\winget.exe");
    let mut child = Command::new(winget)
        .args(args)
        .args([
            "--source",
            "winget",
            "--disable-interactivity",
            "--output-locale",
            "en-US",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(if verb == "download" {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let (code, bytes) = collect(&mut child, deadline, cancelled).inspect_err(|_| {
        let _ = child.kill();
        let _ = child.wait();
    })?;
    match code {
        0 => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        0x8A150014 if verb == "search" => Ok(String::new()),
        _ => Err(io::Error::other(format!(
            "WinGet could not {verb} this package in user scope (0x{code:08X})."
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn winget_columns_use_utf16_and_require_exact_package_labels() {
        let output = "Name           Id             Version\r\n-------------------------------------\r\n\
                    Éditeur ✨      Example.App    2.3.4-beta   winget\r\n\
                    Other          Broken…        2.3.0\r\n";
        assert_eq!(
            parse_search(output),
            [json!({"name":"Éditeur ✨","id":"Example.App","version":"2.3.4-beta"})]
        );
        for invalid in ["-", "-invalid", "too\nlong", "x"] {
            assert_eq!(
                search(invalid, &|| false).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        assert_eq!(
            search("example", &|| true).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
    }
}
