//! Local broker refresh handoff. The signed, machine-bound trial cannot
//! participate in a remote replacement. The registered account supplies only
//! a one-use readiness signal, never an executable or destination path.
use super::{DENIED, INVALID, PUBLISHER, Paths, Registration, guid, need, same, service, storage};
use serde_json::json;
use std::{
    fs::File,
    io,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{Storage::FileSystem::*, System::Threading::CREATE_NO_WINDOW};

fn valid_signal(path: &Path, expected: &Path) -> bool {
    path.as_os_str().len() <= 1024
        && path.parent().is_some_and(|p| same(p, expected))
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".ready"))
            .is_some_and(guid)
}

fn lock_directory(dir: &Path) -> io::Result<File> {
    let file = File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir)?;
    let meta = file.metadata()?;
    need(meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)?;
    Ok(file)
}

pub(crate) fn refresh_worker(p: &Paths, args: &[String]) -> io::Result<i32> {
    // The third parameter is an incoming remote transaction. A private trial
    // must decline it before spawning a helper or touching its signal files.
    let [action, input] = args else {
        return Err(DENIED.into());
    };
    let user = Registration::at(p, PUBLISHER, p.config())?;
    let profile = service::registered_profile(&user)?;
    let dir = profile.join(r"AppData\Local\RemoteDebugger\support-refresh");
    let signal = Path::new(input);
    if !valid_signal(signal, &dir) {
        return Err(DENIED.into());
    }
    // Hold each user-writable ancestor open against replacement throughout
    // the handshake, including creation of the bounded result file.
    let _locks = dir
        .ancestors()
        .take_while(|d| d.starts_with(&profile))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(lock_directory)
        .collect::<io::Result<Vec<_>>>()?;
    let result = storage::suffix(signal, ".result");
    storage::safe(&result)?;
    storage::safe(signal)?;
    need(!result.try_exists()?)?;
    if action == "--support-refresh-launch" {
        need(!signal.try_exists()?)?;
        Command::new(p.app())
            .arg("--support-refresh-worker")
            .arg(signal)
            .current_dir(&p.product)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        return Ok(0);
    }
    if action != "--support-refresh-worker" {
        return Err(INVALID.into());
    }
    let outcome = (|| {
        let until = Instant::now() + Duration::from_secs(120);
        while !signal.try_exists()? {
            if Instant::now() >= until {
                return Err(io::ErrorKind::TimedOut.into());
            }
            thread::sleep(Duration::from_millis(100));
        }
        // A fresh file is the entire signal. Never interpret its contents.
        storage::read(signal, 256)?;
        storage::remove(signal)?;
        crate::application::refresh()
    })();
    let code = outcome.as_ref().copied().unwrap_or(2);
    let error = outcome
        .as_ref()
        .err()
        .map(|_| "Protected service refresh failed.");
    storage::write(&result, &json!({"exitCode":code, "error":error}))?;
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refresh_accepts_only_registered_one_use_signals() {
        let dir = Path::new(r"C:\profile\support-refresh");
        let name = "0123456789abcdef0123456789abcdef.ready";
        assert!(valid_signal(&dir.join(name), dir));
        assert!(!valid_signal(&dir.join("child").join(name), dir));
        assert!(!valid_signal(
            &dir.join("../support-refresh").join(name),
            dir
        ));
        for other in [
            "x.ready",
            "0123456789abcdef0123456789abcdef.ready.result",
            "file.exe",
        ] {
            assert!(!valid_signal(&dir.join(other), dir));
        }
    }
}
