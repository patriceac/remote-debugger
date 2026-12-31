//! Advertise the local console account and wake the broker for likely work.
//! Only the signed broker verifies a ticket, claims it or runs a job.
use crate::{Install, ensure_local};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use windows_sys::Win32::{
    Foundation::{ERROR_NO_TOKEN, GetLastError, LocalFree},
    Security::{Authorization::ConvertSidToStringSidW, *},
    Storage::FileSystem::*,
    System::RemoteDesktop::*,
};

fn account_id(target: &str, sid: &str) -> String {
    format!(
        "{:X}",
        Sha256::digest(format!("RemoteDebugger.WindowsUser.v1|{target}|{sid}"))
    )
}

fn console(include_name: bool) -> io::Result<Option<(u32, String, String)>> {
    #[repr(C)]
    struct User {
        token: TOKEN_USER,
        _sid: [u8; SECURITY_MAX_SID_SIZE as usize],
    }
    unsafe {
        let session = WTSGetActiveConsoleSessionId();
        if matches!(session, 0 | u32::MAX) {
            return Ok(None);
        }
        let mut token = null_mut();
        if WTSQueryUserToken(session, &mut token) == 0 {
            if GetLastError() == ERROR_NO_TOKEN {
                return Ok(None);
            }
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut user: User = std::mem::zeroed();
        let mut text = null_mut();
        let mut size = 0;
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            (&raw mut user).cast(),
            size_of::<User>() as u32,
            &mut size,
        ) == 0
            || ConvertSidToStringSidW(user.token.User.Sid, &mut text) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        let mut display = String::new();
        if include_name {
            let (mut user_name, mut domain) = ([0u16; 257], [0u16; 257]);
            let (mut n, mut d, mut kind) = (user_name.len() as u32, domain.len() as u32, 0);
            if LookupAccountSidW(
                null(),
                user.token.User.Sid,
                user_name.as_mut_ptr(),
                &mut n,
                domain.as_mut_ptr(),
                &mut d,
                &mut kind,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let domain = String::from_utf16_lossy(&domain[..d as usize]);
            let name = String::from_utf16_lossy(&user_name[..n as usize]);
            if d > 0 {
                display = format!("{}\\", domain.trim_end_matches('\0'));
            }
            display.push_str(name.trim_end_matches('\0'));
        }
        if WTSGetActiveConsoleSessionId() != session {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(Some((session, sid, display)))
    }
}

fn unlocked(session: u32) -> bool {
    unsafe {
        let mut ptr = null_mut();
        let mut bytes = 0;
        if WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            session,
            WTSSessionInfoEx,
            &mut ptr,
            &mut bytes,
        ) == 0
            || ptr.is_null()
        {
            return false;
        }
        let valid = bytes as usize >= size_of::<WTSINFOEXW>() && {
            let info = &*ptr.cast::<WTSINFOEXW>();
            let data = &info.Data.WTSInfoExLevel1;
            info.Level == 1
                && data.SessionId == session
                && data.SessionState == WTSActive
                && data.SessionFlags == WTS_SESSIONSTATE_UNLOCK as i32
        };
        WTSFreeMemory(ptr.cast());
        valid && WTSGetActiveConsoleSessionId() == session
    }
}

pub(super) fn registered_session(registered_sid: &str) -> Option<u32> {
    let (session, sid, _) = console(false).ok()??;
    (sid == registered_sid && unlocked(session)).then_some(session)
}

fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || meta.len() > 8192
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; meta.len() as usize];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn hash(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase())
}

fn mailbox(paths: &Install, require_request: bool) -> io::Result<(PathBuf, String)> {
    // Install.product is fixed to the service's protected Program Files directory.
    let updater = paths.product.join("Updater");
    let private = updater.join("Private");
    let support = paths.product.join("Support");
    for path in [
        paths.product.parent().ok_or(io::ErrorKind::InvalidInput)?,
        &paths.product,
        &support,
        &updater,
        &private,
    ] {
        ensure_local(path)?;
    }
    if require_request {
        // The normal idle path stops here, without reading any files or querying WTS.
        ensure_local(&private.join("software-request.json"))?;
    }
    for marker in [
        updater.join("applying.json"),
        updater.join("removing"),
        support.join("pending-update.json"),
    ] {
        if !matches!(fs::symlink_metadata(marker), Err(e) if e.kind() == io::ErrorKind::NotFound) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
    }
    let target =
        String::from_utf8(read(&updater.join("enrolled.txt"))?).map_err(io::Error::other)?;
    if !hash(&target) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok((private, target))
}

pub fn refresh(paths: &Install) -> io::Result<()> {
    let (private, target) = mailbox(paths, false)?;
    let (account, name) = console(true)?
        .map(|(_, sid, name)| (account_id(&target, &sid), name))
        .unwrap_or_default();
    let now = OffsetDateTime::now_utc();
    let seen = now.format(&Rfc3339).map_err(io::Error::other)?;
    let data = json!({"account": account, "accountName": name, "seen": seen});
    let dest = private.join("console.json");
    if let Err(e) = ensure_local(&dest)
        && e.kind() != io::ErrorKind::NotFound
    {
        return Err(e);
    }
    // Never open or truncate the broker's temporary file.
    let tmp = private.join(format!("console.{}.new", now.unix_timestamp_nanos()));
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&tmp)?;
    let result = (|| {
        file.write_all(data.to_string().as_bytes())?;
        file.sync_all()?;
        drop(file);
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        if unsafe {
            MoveFileExW(
                wide(&tmp).as_ptr(),
                wide(&dest).as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn timestamp(value: &Value) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(value.as_str()?, &Rfc3339).ok()
}

fn pending(request: &Value, response: &Value, target: &str, now: OffsetDateTime) -> bool {
    let Some(until) = timestamp(&request["until"]) else {
        return false;
    };
    let order = &request["order"];
    let (Some(issued), Some(expires), Some(signature)) = (
        order["issued"].as_i64(),
        order["expires"].as_i64(),
        order["signature"].as_str(),
    ) else {
        return false;
    };
    if until <= now
        || until > now + Duration::minutes(2)
        || !matches!(
            request["phase"].as_str(),
            Some("prepare" | "inspect" | "install")
        )
        || order["operation"] != "install"
        || order["target"] != target
        || !order["actor"].as_str().is_some_and(hash)
        || !order["sha256"].as_str().is_some_and(hash)
        || !order["packageId"].as_str().is_some_and(|p| !p.is_empty())
        || !order["version"].as_str().is_some_and(|v| !v.is_empty())
        || !order["account"].as_str().is_some_and(hash)
        || !order["id"].as_str().is_some_and(|id| {
            id.len() == 32
                && id
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
        || issued <= 0
        || issued > now.unix_timestamp() + 120
        || expires <= now.unix_timestamp()
        || expires <= issued
        || expires - issued > 7 * 86400
        || signature.len() != 88
        || !STANDARD
            .decode(signature)
            .is_ok_and(|bytes| bytes.len() == 64)
    {
        return false;
    }
    // SoftwareResult.Answers includes acknowledgements for a renewed 90s lease.
    response["id"] != order["id"]
        || response["phase"] != request["phase"]
        || (timestamp(&response["until"]) != Some(until)
            && timestamp(&response["at"]).is_some_and(|at| at < until - Duration::seconds(90)))
}

fn check(paths: &Install) -> io::Result<bool> {
    let (private, target) = mailbox(paths, true)?;
    let request: Value = serde_json::from_slice(&read(&private.join("software-request.json"))?)?;
    let response: Value = match read(&private.join("software-result.json")) {
        Ok(data) => serde_json::from_slice(&data)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Value::Null,
        Err(e) => return Err(e),
    };
    if !pending(&request, &response, &target, OffsetDateTime::now_utc()) {
        return Ok(false);
    }
    Ok(console(false)?.is_some_and(|(session, sid, _)| {
        request["order"]["account"] == account_id(&target, &sid) && unlocked(session)
    }))
}

pub fn needs_broker(paths: &Install) -> bool {
    check(paths).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_and_renewed_dispatch_match_the_managed_mailbox() {
        let target = "A".repeat(64);
        let account = account_id(&target, "S-1-5-21-555");
        assert_eq!(
            account,
            "29E3082842F08E85BA71B4F7C6E5541EB1C480B557131081A942644CC6FF352C"
        );
        let now = OffsetDateTime::from_unix_timestamp(1767268800).unwrap();
        let mut request = json!({
            "order":{"operation":"install", "target":target, "account":account, "id":"a".repeat(32),
                     "actor":"B".repeat(64), "sha256":"C".repeat(64), "packageId":"solitaire-collection",
                     "version":"1.0.0", "issued":1767268790, "expires":1767272400,
                     "signature":STANDARD.encode([0_u8;64])},
            "phase":"prepare", "until":"2026-01-01T12:01:30+00:00"
        });
        assert!(pending(&request, &Value::Null, &target, now));
        assert!(!pending(
            &request,
            &Value::Null,
            &target,
            now + Duration::seconds(90)
        ));
        assert!(!pending(&request, &Value::Null, &"B".repeat(64), now));
        let result = json!({"id":"a".repeat(32), "phase":"prepare", "at":"2026-01-01T12:00:00Z",
                            "until":"2026-01-01T12:00:30Z"});
        assert!(!pending(&request, &result, &target, now));
        request["order"]["signature"] = Value::Null;
        assert!(!pending(&request, &Value::Null, &target, now));
    }
}
