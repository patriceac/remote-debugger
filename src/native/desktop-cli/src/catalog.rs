//! Read-only catalog requests. Review, publication and removal remain with
//! the signed installer verifier until all of its package formats are ported.
#[path = "../../update-job/src/catalog/entry.rs"]
mod entry;
use entry::{Entry, label};
use p256::ecdsa::VerifyingKey;
use rd_controller::Controller;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io::{self, Read},
    os::windows::{ffi::OsStringExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr::null_mut,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::CloseHandle,
    Security::*,
    System::{
        Com::CoTaskMemFree,
        Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler},
        Threading::{CREATE_NO_WINDOW, GetCurrentProcess, OpenProcessToken},
    },
    UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath},
};

const ENROLL: &str = "Only an enrolled controller can discover or support another device.";

fn verified(data: &[u8], key: &VerifyingKey) -> io::Result<Value> {
    let mut entries: Vec<Entry> = serde_json::from_slice(data)?;
    for item in &mut entries {
        item.verify(key)?;
        item.signature.clear();
    }
    Ok(json!({"ok":true,"entries":entries}))
}

fn list(controller: &Controller) -> io::Result<Value> {
    let key = entry::authority()?;
    let data = controller.signed_catalog()?;
    verified(&data, &key)
}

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

fn winget() -> io::Result<PathBuf> {
    // Resolve only the signed-in user's package manager alias, never PATH.
    let mut text = null_mut();
    unsafe {
        if SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, null_mut(), &mut text) < 0
            || text.is_null()
        {
            return Err(io::Error::other("Windows Package Manager is unavailable."));
        }
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        let dir = PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(text, len)));
        CoTaskMemFree(text.cast());
        Ok(dir.join(r"Microsoft\WindowsApps\winget.exe"))
    }
}

fn standard_user() -> bool {
    // Match UserSoftware.StandardUser. Never start winget if token evidence is unavailable.
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut size = 0;
        let mut info = [0usize; 16];
        let mut elevated = 1u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut elevated).cast(),
            4,
            &mut size,
        ) != 0
            && elevated == 0
            && GetTokenInformation(
                token,
                TokenUser,
                info.as_mut_ptr().cast(),
                size_of_val(&info) as u32,
                &mut size,
            ) != 0;
        CloseHandle(token);
        if !ok {
            return false;
        }
        let user = (*info.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        if user.is_null()
            || IsWellKnownSid(user, WinLocalSystemSid) != 0
            || IsWellKnownSid(user, WinAnonymousSid) != 0
        {
            return false;
        }
        for kind in [WinBuiltinGuestsSid, WinBuiltinAdministratorsSid] {
            let mut sid = [0u32; 20];
            let mut yes = 0;
            size = size_of_val(&sid) as u32;
            if CreateWellKnownSid(kind, null_mut(), sid.as_mut_ptr().cast(), &mut size) == 0
                || CheckTokenMembership(null_mut(), sid.as_mut_ptr().cast(), &mut yes) == 0
                || yes != 0
            {
                return false;
            }
        }
        true
    }
}

static CANCELLED: AtomicBool = AtomicBool::new(false);
unsafe extern "system" fn interrupt(event: u32) -> i32 {
    if matches!(event, CTRL_BREAK_EVENT | CTRL_C_EVENT) {
        CANCELLED.store(true, Ordering::Release);
        return 1;
    }
    0
}

fn search(query: &str) -> io::Result<Value> {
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
    if !standard_user() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Open Remote Debugger as a standard user.",
        ));
    }
    let mut child = Command::new(winget()?)
        .args([
            "search",
            "--query",
            query,
            "--count",
            "30",
            "--source",
            "winget",
            "--disable-interactivity",
            "--output-locale",
            "en-US",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let begin = Instant::now();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Missing WinGet output."))?;
    let output = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
        io::Result::Ok(bytes)
    });
    let installed = unsafe { SetConsoleCtrlHandler(Some(interrupt), 1) } != 0;
    let status = loop {
        if begin.elapsed() >= Duration::from_secs(60) || CANCELLED.load(Ordering::Acquire) {
            break Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "The operation was canceled.",
            ));
        }
        match child.try_wait() {
            Ok(Some(status)) if output.is_finished() => break Ok(status),
            Ok(_) => thread::sleep(Duration::from_millis(20)),
            Err(e) => break Err(e),
        }
    };
    if installed {
        unsafe {
            SetConsoleCtrlHandler(Some(interrupt), 0);
        }
    }
    if status.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let status = status?;
    let bytes = output
        .join()
        .map_err(|_| io::Error::other("WinGet output unavailable."))??;
    if bytes.len() > 1024 * 1024 {
        return Err(io::Error::other("WinGet output too large."));
    }
    let code = status.code().unwrap_or(-1) as u32;
    let results = match code {
        0 => parse_search(&String::from_utf8_lossy(&bytes)),
        0x8A150014 => vec![],
        _ => {
            return Err(io::Error::other(format!(
                "WinGet could not search this package in user scope (0x{code:08X})."
            )));
        }
    };
    Ok(json!({"ok":true,"results":results}))
}

pub(super) fn run(args: &[String], root: &Path) -> Option<io::Result<(Value, i32)>> {
    let query = match args {
        [_, verb] if verb == "catalog-list" => None,
        [_, verb] if verb == "catalog-search" => Some(""),
        [_, verb, flag, value]
            if verb == "catalog-search" && flag == "--query" && !value.starts_with("--") =>
        {
            Some(value.as_str())
        }
        _ => return None,
    };
    Some((|| {
        let denied = || io::Error::new(io::ErrorKind::PermissionDenied, ENROLL);
        let profile = if root.join("internet.dpapi").try_exists()? {
            Some(Controller::open(root).map_err(|_| denied())?)
        } else if rd_controller::is_admin(root) {
            None
        } else {
            return Err(denied());
        };
        let result =
            match query {
                Some(text) => search(text)?,
                None => list(profile.as_ref().ok_or_else(|| {
                    io::Error::other("Private Windows maintenance is unavailable.")
                })?)?,
            };
        Ok((result, 0))
    })())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use entry::display_label;
    use p256::ecdsa::{Signature, SigningKey, signature::Signer};

    #[test]
    fn catalog_requires_valid_metadata_and_signatures_on_every_record() {
        let mut row = json!({
            "id":format!("app-{}","a".repeat(64)), "name":"Test App", "version":"2.3.4-beta",
            "kind":"msi", "source":"winget", "wingetId":"Example.App",
            "publisher":"Vendor", "publisherSha256":"B".repeat(64), "sha256":"A".repeat(64),
            "size":42, "signature":""
        });
        let item: Entry = serde_json::from_value(row.clone()).unwrap();
        let key = SigningKey::from_slice(&[0x42; 32]).unwrap();
        let message = item.message().unwrap();
        assert_eq!(
            message,
            format!(
                "RemoteDebugger.Catalog.v1|app-{}|Test App|2.3.4-beta|msi|winget|Example.App|Vendor|{}|{}|42",
                "a".repeat(64),
                "B".repeat(64),
                "A".repeat(64)
            )
        );
        let signature: Signature = key.sign(message.as_bytes());
        row["signature"] = STANDARD.encode(signature.to_bytes()).into();
        let good = serde_json::to_vec(&[&row]).unwrap();
        let result = verified(&good, key.verifying_key()).unwrap();
        assert_eq!(result["entries"][0]["signature"], "");
        assert_eq!(result["entries"][0]["wingetId"], "Example.App");
        let mut changed = row.clone();
        changed["size"] = 43.into();
        assert!(
            verified(
                &serde_json::to_vec(&[row, changed]).unwrap(),
                key.verifying_key()
            )
            .is_err()
        );
        assert!(!display_label("App\u{202e}exe"));
        assert!(!display_label("Vendor|Other"));
    }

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
                search(invalid).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn reads_require_authority_and_do_not_claim_review_or_mutations() {
        for verb in [
            "catalog-list",
            "catalog-search",
            "catalog-review",
            "catalog-add",
            "catalog-remove",
        ] {
            let args = ["cli".to_owned(), verb.to_owned()];
            let response = run(&args, Path::new(""));
            if matches!(verb, "catalog-list" | "catalog-search") {
                assert_eq!(
                    response.unwrap().unwrap_err().kind(),
                    io::ErrorKind::PermissionDenied
                );
            } else {
                assert!(response.is_none());
            }
        }
    }
}
