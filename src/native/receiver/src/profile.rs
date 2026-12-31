use super::{Event, StartError};
use base64::{Engine, engine::general_purpose::STANDARD};
use hyper::Uri;
use rd_device_proof::Identity;
use serde::Deserialize;
mod desktop;
#[path = "sharing.rs"]
mod sharing;
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, LocalFree},
    Security::{
        Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
        GetTokenInformation, IsWellKnownSid, TOKEN_QUERY, TOKEN_USER, TokenUser, WinLocalSystemSid,
    },
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    },
    System::{
        RemoteDesktop::ProcessIdToSessionId,
        SystemInformation::{ComputerNameNetBIOS, GetComputerNameExW},
        Threading::{GetCurrentProcess, GetCurrentProcessId, OpenProcessToken},
    },
};
use zeroize::{Zeroize, Zeroizing};

const FILES: [&str; 4] = [
    "profile.dpapi",
    "internet.dpapi",
    "identity.pfx.dpapi",
    "internet-invitation.dpapi",
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    enabled: bool,
    certificate: Option<String>,
    invitation: Option<String>,
    internet: Option<Internet>,
    #[serde(default)]
    registered_user_sid: String,
    #[serde(default)]
    desktop_root: String,
}

impl Drop for Profile {
    fn drop(&mut self) {
        self.certificate.zeroize();
        self.invitation.zeroize();
    }
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Internet {
    security_id: String,
    #[serde(default)]
    group_id: String,
    relay_url: String,
    // The host commits migration before the receiver may use this profile.
    access_key: Option<serde::de::IgnoredAny>,
    pairing_key: Option<serde::de::IgnoredAny>,
}

impl Internet {
    fn sharing_scope(&self, fingerprint: &str) -> String {
        sharing::scope(
            &self.relay_url,
            &self.security_id,
            &self.group_id,
            fingerprint,
        )
    }

    fn needs_migration(&self) -> bool {
        self.access_key.is_some() || self.pairing_key.is_some()
    }

    fn checked(&self, root: &Path) -> Result<(Uri, PathBuf), StartError> {
        use StartError::*;
        if self.needs_migration() {
            return Err(Unsupported);
        }
        if !is_hex(&self.security_id, 32) || !is_hex(&self.group_id, 64) {
            return Err(Invalid);
        }
        let marker = root.join(format!(
            "removed-{}.dpapi",
            self.security_id.to_ascii_lowercase()
        ));
        if !absent(&marker)? {
            return Err(Revoked);
        }
        Ok((relay_origin(&self.relay_url).ok_or(Invalid)?, marker))
    }
}

#[derive(Deserialize)]
struct Invitation {
    id: String,
    key: String,
}

pub(super) struct Enrollment {
    pub name: String,
    pub identity: Arc<Identity>,
    pub sharing_scope: String,
    pub session: String,
    pub key: Zeroizing<String>,
    pub group_id: String,
    pub origin: Uri,
    registered_sid: Option<String>,
    dir: PathBuf,
    marker: PathBuf,
    stamps: [(u64, u64); 4],
    revoked: AtomicBool,
}

impl Enrollment {
    pub fn load(root: &Path, registered_sid: &str) -> Result<Self, StartError> {
        // Match the broker's service-session and CurrentUser DPAPI boundaries.
        if !is_service_account()
            || !root.is_absolute()
            || !root.ends_with(r"RemoteDebugger\Support\Unattended")
            || registered_sid.is_empty()
        {
            return Err(StartError::Invalid);
        }
        Self::read(root, registered_sid)
    }

    fn read(root: &Path, registered_sid: &str) -> Result<Self, StartError> {
        use StartError::*;
        directory(root)?;
        if absent(&root.join(FILES[0]))? {
            return Err(Missing);
        }
        let profile_stamp = stamp(&root.join(FILES[0]))?;
        let raw = unprotect(&root.join(FILES[0]))?;
        let profile: Profile = serde_json::from_slice(&raw).map_err(|_| Invalid)?;
        if !profile.enabled {
            return Err(Disabled);
        }
        if profile.registered_user_sid != registered_sid
            || !Path::new(&profile.desktop_root).is_absolute()
        {
            return Err(Invalid);
        }
        let config = profile.internet.as_ref().ok_or(Unsupported)?;
        let (origin, marker) = config.checked(root)?;
        let stamps = snapshot(root, true)?;
        if profile_stamp != stamps[0] {
            return Err(Invalid);
        }
        let stored: Internet =
            serde_json::from_slice(&unprotect(&root.join(FILES[1]))?).map_err(|_| Invalid)?;
        if stored.needs_migration() {
            return Err(Unsupported);
        }
        if &stored != config {
            return Err(Invalid);
        }

        // Configure() writes four protected files. Reject incomplete or interleaved updates.
        let registered = |i: usize, encoded: Option<&str>, max: usize| {
            let plain = unprotect(&root.join(FILES[i]))?;
            if plain.is_empty()
                || plain.len() > max
                || encoded != Some(Zeroizing::new(STANDARD.encode(&*plain)).as_str())
            {
                return Err(Invalid);
            }
            Ok(plain)
        };
        let pfx = registered(2, profile.certificate.as_deref(), 16384)?;
        let identity = Arc::new(Identity::from_pfx(&pfx).map_err(|_| Invalid)?);
        let invitation = registered(3, profile.invitation.as_deref(), 2048)?;
        let (session, key) = invitation_parts(&invitation)?;
        Self {
            name: computer_name()?,
            sharing_scope: config.sharing_scope(identity.fingerprint()),
            identity,
            session,
            key,
            group_id: config.group_id.clone(),
            origin,
            dir: root.into(),
            marker,
            stamps,
            registered_sid: Some(registered_sid.into()),
            revoked: AtomicBool::new(false),
        }
        .validated()
    }

    fn validated(self) -> Result<Self, StartError> {
        use StartError::*;
        if let Some(reason) = self.changed() {
            return Err(if matches!(reason, Event::Removed) {
                Revoked
            } else {
                Invalid
            });
        }
        Ok(self)
    }

    pub fn support_id(&self) -> String {
        let s = &self.session;
        format!("RD-{}-{}-{}-{}", &s[..4], &s[4..8], &s[8..12], &s[12..])
    }

    pub fn changed(&self) -> Option<Event> {
        if self.revoked.load(Ordering::Acquire) {
            return Some(Event::Removed);
        }
        let machine = self.registered_sid.is_some();
        if (!machine && !absent(&self.dir.join(FILES[0])).unwrap_or(false))
            || snapshot(&self.dir, machine).ok() != Some(self.stamps)
        {
            return Some(Event::ProfileChanged);
        }
        match absent(&self.marker) {
            Ok(true) => None,
            Ok(false) => Some(Event::Removed),
            Err(_) => Some(Event::ProfileChanged),
        }
    }

    // Called only for a TLS-authenticated HTTP 410 on this exact registration.
    // A previous connection may finish after a replacement profile was installed.
    pub fn revoked_by_relay(&self) -> Event {
        // A failed disk write must not permit a still-running session to
        // reuse this enrollment after an authenticated removal.
        self.revoked.store(true, Ordering::Release);
        match self.mark_removed() {
            Ok(()) | Err(StartError::Revoked) => Event::Removed,
            Err(_) => Event::ProfileChanged,
        }
    }

    fn mark_removed(&self) -> Result<(), StartError> {
        // Deny replacement or mutation until the marker and cleanup are complete.
        let _locks = files(self.registered_sid.is_some())
            .iter()
            .map(|name| {
                OpenOptions::new()
                    .read(true)
                    .share_mode(FILE_SHARE_READ)
                    .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                    .open(self.dir.join(name))
            })
            .collect::<io::Result<Vec<_>>>()?;
        let current = match &self.registered_sid {
            Some(sid) => Self::read(&self.dir, sid)?,
            None => Self::desktop(&self.dir, None)?,
        };
        if self.stamps != current.stamps
            || self.marker != current.marker
            || self.identity.fingerprint() != current.identity.fingerprint()
            || self.session != current.session
            || self.key != current.key
            || self.origin != current.origin
            || self.group_id != current.group_id
        {
            return Err(StartError::Invalid);
        }
        let digest = self.identity.fingerprint().as_bytes();
        let mut bytes = [0; 32];
        for (byte, pair) in bytes.iter_mut().zip(digest.as_chunks::<2>().0) {
            *byte = u8::from_str_radix(
                std::str::from_utf8(pair).map_err(|_| StartError::Invalid)?,
                16,
            )
            .map_err(|_| StartError::Invalid)?;
        }
        publish(&self.marker, &mut bytes, false)?;
        // Match PrivateAccess.MarkRemoved. The SYSTEM presence account never
        // installs a desktop RunOnce entry, so no user's registry is touched.
        for name in [
            "controller.connection",
            "update-session.resume",
            "restart-session.resume",
            "agent.auth",
        ] {
            let path = self.dir.join(name);
            if fs::symlink_metadata(&path).is_ok_and(|m| {
                m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            }) {
                let _ = fs::remove_file(path);
            }
        }
        Ok(())
    }
}

fn invitation_parts(plain: &[u8]) -> Result<(String, Zeroizing<String>), StartError> {
    let invite: Invitation = serde_json::from_slice(plain).map_err(|_| StartError::Invalid)?;
    let key = Zeroizing::new(invite.key);
    let id = invite.id.trim().replace('-', "").to_ascii_uppercase();
    let session = id.strip_prefix("RD").unwrap_or(&id);
    if !is_hex(&key, 64) || !is_hex(session, 16) {
        return Err(StartError::Invalid);
    }
    Ok((session.into(), key))
}

fn directory(root: &Path) -> Result<(), StartError> {
    for dir in root.ancestors() {
        match fs::symlink_metadata(dir) {
            Ok(m) if m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 => {}
            Ok(_) => return Err(StartError::Invalid),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(StartError::Missing),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn absent(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

fn publish(path: &Path, data: &mut [u8], replace: bool) -> io::Result<()> {
    let encrypted = dpapi(data, true)?;
    let temp = path.with_extension(format!(
        "{}.new",
        u64::from_ne_bytes(super::relay::random()?)
    ));
    let mut file = fs::File::create_new(&temp)?;
    let result = (|| {
        file.write_all(&encrypted)?;
        file.sync_all()?;
        drop(file);
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let flags = MOVEFILE_WRITE_THROUGH
            | if replace {
                MOVEFILE_REPLACE_EXISTING
            } else {
                0
            };
        // Same-directory move publishes the encrypted file in one operation.
        // A revocation marker or first invitation cannot replace a competing writer.
        if unsafe { MoveFileExW(wide(&temp).as_ptr(), wide(path).as_ptr(), flags) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })();
    let _ = fs::remove_file(temp);
    result
}

pub(super) fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|c| c.is_ascii_hexdigit())
}

fn relay_origin(s: &str) -> Option<Uri> {
    let origin: Uri = s.parse().ok()?;
    let authority = origin.authority()?;
    if origin.scheme_str()? != "https"
        || authority.as_str().contains('@')
        || origin.host()?.is_empty()
        || origin.path() != "/"
        || origin.query().is_some()
        || s.contains('#')
        || authority.as_str() != authority.host() && !matches!(authority.port_u16(), Some(1..))
    {
        return None;
    }
    Some(origin)
}

fn stamp(path: &Path) -> io::Result<(u64, u64)> {
    let m = fs::symlink_metadata(path)?;
    if !m.is_file() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || m.len() > 65536 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok((m.last_write_time(), m.len()))
}

fn files(machine: bool) -> &'static [&'static str] {
    if machine { &FILES } else { &FILES[1..] }
}

fn snapshot(dir: &Path, machine: bool) -> io::Result<[(u64, u64); 4]> {
    let mut stamps = [(0, 0); 4];
    for (s, name) in stamps.iter_mut().rev().zip(files(machine).iter().rev()) {
        *s = stamp(&dir.join(name))?;
    }
    Ok(stamps)
}

fn unprotect(path: &Path) -> io::Result<Zeroizing<Vec<u8>>> {
    let mut cipher = Vec::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?
        .take(65537)
        .read_to_end(&mut cipher)?;
    if cipher.is_empty() || cipher.len() > 65536 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    dpapi(&mut cipher, false)
}

fn dpapi(data: &mut [u8], protect: bool) -> io::Result<Zeroizing<Vec<u8>>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // DPAPI allocates a single buffer owned by LocalFree. Wipe both copies.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if output.pbData.is_null() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let data = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let plaintext = Zeroizing::new(data.to_vec());
        data.zeroize();
        LocalFree(output.pbData.cast());
        Ok(plaintext)
    }
}

fn is_service_account() -> bool {
    let mut session = u32::MAX;
    let mut token = null_mut();
    let mut info = [0usize; 32];
    let mut size = 0;
    // TOKEN_USER and its SID fit in this aligned buffer. Only use it on success.
    unsafe {
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut session) == 0
            || session != 0
            || OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0
        {
            return false;
        }
        let ok = GetTokenInformation(
            token,
            TokenUser,
            info.as_mut_ptr().cast(),
            size_of_val(&info) as u32,
            &mut size,
        );
        CloseHandle(token);
        ok != 0
            && IsWellKnownSid(
                (*info.as_ptr().cast::<TOKEN_USER>()).User.Sid,
                WinLocalSystemSid,
            ) != 0
    }
}

fn computer_name() -> io::Result<String> {
    let mut name = [0u16; 128];
    let mut len = name.len() as u32;
    if unsafe { GetComputerNameExW(ComputerNameNetBIOS, name.as_mut_ptr(), &mut len) } == 0 {
        return Err(io::Error::last_os_error());
    }
    String::from_utf16(&name[..len as usize]).map_err(io::Error::other)
}

#[test]
fn sharing_scope_matches_windows_sharing() {
    let profile: Internet = serde_json::from_value(serde_json::json!({
        "relayUrl":"https://example.test", "securityId":"A".repeat(32), "groupId":"B".repeat(64)
    }))
    .unwrap();
    assert_eq!(
        profile.sharing_scope(&"F".repeat(64)),
        "E5864929C7FDBDDDF33316CC62F337912D6B00A253AE7050AE0C805ED49BF8E4"
    );
}

#[test]
fn accepts_only_authenticated_relay_origins() {
    assert!(relay_origin("https://example.test").is_some());
    assert!(relay_origin("https://example.test:444/").is_some());
    assert!(relay_origin("https://[::1]:444/").is_some());
    for invalid in [
        "http://example.test",
        "https://a@example.test",
        "https://example.test/path",
        "https://example.test?test",
        "https://example.test#bad",
        "https://example.test:invalid",
        "https://example.test:65536",
        "https://example.test:0",
    ] {
        assert!(relay_origin(invalid).is_none());
    }
}

#[test]
fn revocation_never_removes_an_updated_profile() {
    let pfx = rd_update_job::identity::receiver().unwrap();
    let temp = std::env::temp_dir().join(format!(
        "rd-profile-{}",
        u64::from_ne_bytes(super::relay::random().unwrap())
    ));
    fs::create_dir(&temp).unwrap();
    let config = serde_json::json!({"relayUrl":"https://example.test","securityId":"A".repeat(32),"groupId":"B".repeat(64)});
    let invitation = serde_json::json!({"id":"C".repeat(16),"key":"D".repeat(64)}).to_string();
    let profile = serde_json::json!({
        "enabled":true, "registeredUserSid":"local-test", "desktopRoot":r"C:\Sample",
        "certificate": STANDARD.encode(&*pfx), "invitation":STANDARD.encode(&invitation), "internet":config,
    });
    let save = |index: usize, mut data: Vec<u8>| {
        let encrypted = dpapi(&mut data, true).unwrap();
        data.zeroize();
        fs::write(temp.join(FILES[index]), &*encrypted).unwrap();
    };
    // Both desktop and broker read the same invitation without touching any
    // live settings. A read-only sync cannot create a missing invitation.
    let trial = temp.join("pending-update.json");
    let desktop = |start| crate::Profile::desktop(&temp, start, trial.clone());
    assert!(desktop(None).unwrap().is_none());
    save(1, config.to_string().into_bytes());
    save(2, pfx.to_vec());
    assert!(desktop(None).is_err());
    assert!(!temp.join(FILES[3]).exists());
    let active = desktop(Some(false)).unwrap().unwrap();
    let support_id = active.support_id();
    assert_eq!(desktop(None).unwrap().unwrap().support_id(), support_id);
    assert_eq!(
        desktop(Some(true)).unwrap().unwrap().support_id(),
        support_id
    );
    fs::write(&trial, []).unwrap();
    assert_eq!(
        desktop(Some(false)).unwrap().unwrap().support_id(),
        support_id
    );
    fs::remove_file(trial.clone()).unwrap();
    let next = desktop(Some(false)).unwrap().unwrap();
    assert_ne!(next.support_id(), support_id);
    assert!(!active.current() && next.current());

    save(0, profile.to_string().into_bytes());
    assert!(desktop(None).is_err());
    // Let the existing broker finish a one-time migration if the two files
    // straddle its atomic profile replacements. Never use legacy bearer keys.
    let legacy = serde_json::json!({"relayUrl":"https://example.test","securityId":"A".repeat(32),
        "accessKey":"B".repeat(64),"pairingKey":"C".repeat(64)});
    save(1, legacy.to_string().into_bytes());
    save(3, invitation.into_bytes());
    assert!(matches!(
        Enrollment::read(&temp, "local-test"),
        Err(StartError::Unsupported)
    ));
    save(1, config.to_string().into_bytes());
    let enrollment = Enrollment::read(&temp, "local-test").unwrap();
    assert!(matches!(
        Enrollment::read(&temp, "other"),
        Err(StartError::Invalid)
    ));
    assert_eq!(enrollment.support_id(), "RD-CCCC-CCCC-CCCC-CCCC");
    // Rewrite the protected profile while an earlier registration is pending.
    let mut next = profile;
    next["desktopRoot"] = r"C:\Second-desktop".into();
    save(0, next.to_string().into_bytes());
    let pending = temp.join("update-session.resume");
    fs::write(&pending, []).unwrap();
    assert!(matches!(
        enrollment.revoked_by_relay(),
        Event::ProfileChanged
    ));
    assert!(!enrollment.marker.exists() && pending.exists());
    let fresh = Enrollment::read(&temp, "local-test").unwrap();
    assert!(matches!(fresh.revoked_by_relay(), Event::Removed));
    assert!(!pending.exists());
    let marker = unprotect(&fresh.marker).unwrap();
    assert_eq!(
        marker
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<String>(),
        fresh.identity.fingerprint()
    );
    assert!(matches!(
        Enrollment::read(&temp, "local-test"),
        Err(StartError::Revoked)
    ));
    for name in FILES {
        fs::remove_file(temp.join(name)).unwrap();
    }
    fs::remove_file(fresh.marker).unwrap();
    fs::remove_dir(temp).unwrap();
}
