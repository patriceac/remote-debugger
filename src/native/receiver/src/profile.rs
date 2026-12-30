use super::{Event, StartError};
use base64::{Engine, engine::general_purpose::STANDARD};
use hyper::Uri;
use rd_device_proof::Identity;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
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
    // Legacy profiles require the managed migration before native use.
    access_key: Option<serde::de::IgnoredAny>,
    pairing_key: Option<serde::de::IgnoredAny>,
}

impl Internet {
    // Match WindowsSharing.Scope exactly, including the original relay URL.
    fn sharing_scope(&self, fingerprint: &str) -> String {
        let value = format!(
            "{}/{}/{}/{}",
            self.relay_url, self.security_id, self.group_id, fingerprint
        );
        format!("{:X}", Sha256::digest(value))
    }

    fn needs_migration(&self) -> bool {
        self.access_key.is_some() || self.pairing_key.is_some()
    }
}

#[derive(Deserialize)]
struct Invitation {
    id: String,
    key: String,
}

pub(super) struct Enrollment {
    pub name: String,
    pub identity: Identity,
    pub sharing_scope: String,
    pub session: String,
    pub key: Zeroizing<String>,
    pub group_id: String,
    pub origin: Uri,
    registered_sid: String,
    dir: PathBuf,
    marker: PathBuf,
    stamps: [(u64, u64); 4],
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
        for dir in root.ancestors() {
            match fs::symlink_metadata(dir) {
                Ok(m) if m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 => {}
                Ok(_) => return Err(Invalid),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Missing),
                Err(e) => return Err(Io(e)),
            }
        }
        if !root.join(FILES[0]).try_exists()? {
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
        if config.needs_migration() {
            return Err(Unsupported);
        }
        if !is_hex(&config.security_id, 32) || !is_hex(&config.group_id, 64) {
            return Err(Invalid);
        }
        let marker = root.join(format!(
            "removed-{}.dpapi",
            config.security_id.to_ascii_lowercase()
        ));
        if marker.try_exists()? {
            return Err(Revoked);
        }
        let origin = relay_origin(&config.relay_url).ok_or(Invalid)?;
        let stamps = snapshot(root)?;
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
        let identity = Identity::from_pfx(&pfx).map_err(|_| Invalid)?;
        let invitation = registered(3, profile.invitation.as_deref(), 2048)?;
        let invite: Invitation = serde_json::from_slice(&invitation).map_err(|_| Invalid)?;
        let key = Zeroizing::new(invite.key);
        if !is_hex(&key, 64) {
            return Err(Invalid);
        }
        let id = invite.id.trim().replace('-', "").to_ascii_uppercase();
        let session = id.strip_prefix("RD").unwrap_or(&id);
        if !is_hex(session, 16) {
            return Err(Invalid);
        }
        let loaded = Self {
            name: computer_name()?,
            sharing_scope: config.sharing_scope(identity.fingerprint()),
            identity,
            session: session.to_owned(),
            key,
            group_id: config.group_id.clone(),
            origin,
            dir: root.into(),
            marker,
            stamps,
            registered_sid: registered_sid.into(),
        };
        if let Some(reason) = loaded.changed() {
            return Err(if matches!(reason, Event::Removed) {
                Revoked
            } else {
                Invalid
            });
        }
        Ok(loaded)
    }

    pub fn support_id(&self) -> String {
        let s = &self.session;
        format!("RD-{}-{}-{}-{}", &s[..4], &s[4..8], &s[8..12], &s[12..])
    }

    pub fn changed(&self) -> Option<Event> {
        if snapshot(&self.dir).ok() != Some(self.stamps) {
            return Some(Event::ProfileChanged);
        }
        match self.marker.try_exists() {
            Ok(false) => None,
            Ok(true) => Some(Event::Removed),
            Err(_) => Some(Event::ProfileChanged),
        }
    }

    // Called only for a TLS-authenticated HTTP 410 on this exact registration.
    // A previous connection may finish after a replacement profile was installed.
    pub fn revoked_by_relay(&self) -> Event {
        match self.mark_removed() {
            Ok(()) | Err(StartError::Revoked) => Event::Removed,
            Err(_) => Event::ProfileChanged,
        }
    }

    fn mark_removed(&self) -> Result<(), StartError> {
        // Deny replacement or mutation until the marker and cleanup are complete.
        let _locks = FILES
            .iter()
            .map(|name| {
                OpenOptions::new()
                    .read(true)
                    .share_mode(FILE_SHARE_READ)
                    .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                    .open(self.dir.join(name))
            })
            .collect::<io::Result<Vec<_>>>()?;
        let current = Self::read(&self.dir, &self.registered_sid)?;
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
        let encrypted = dpapi(&mut bytes, true)?;
        let temp = self.marker.with_extension(format!(
            "{}.new",
            u64::from_ne_bytes(super::relay::random()?)
        ));
        let mut file = fs::File::create_new(&temp)?;
        let write = file.write_all(&encrypted).and_then(|_| file.sync_all());
        drop(file);
        if let Err(e) = write.and_then(|_| fs::rename(&temp, &self.marker)) {
            let _ = fs::remove_file(&temp);
            return Err(StartError::Io(e));
        }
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

fn snapshot(dir: &Path) -> io::Result<[(u64, u64); 4]> {
    let mut stamps = [(0, 0); 4];
    for (i, name) in FILES.iter().enumerate() {
        stamps[i] = stamp(&dir.join(name))?;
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
    use std::process::Command;
    let output = Command::new("pwsh")
        .args(["-NoProfile", "-NonInteractive", "-Command", r#"
            using namespace System.Security.Cryptography
            using namespace System.Security.Cryptography.X509Certificates
            $ErrorActionPreference = 'Stop'
            $rsa = [RSA]::Create(2048)
            $request = [CertificateRequest]::new('CN=RD test',$rsa,[HashAlgorithmName]::SHA256,[RSASignaturePadding]::Pkcs1)
            $cert = $request.CreateSelfSigned([DateTimeOffset]::UtcNow.AddMinutes(-1), [DateTimeOffset]::UtcNow.AddMinutes(5))
            [Console]::OpenStandardOutput().Write($cert.Export([X509ContentType]::Pfx))
        "#]).output().unwrap();
    assert!(output.status.success());
    let pfx = Zeroizing::new(output.stdout);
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
    save(0, profile.to_string().into_bytes());
    // Let the existing broker finish a one-time migration if the two files
    // straddle its atomic profile replacements. Never use legacy bearer keys.
    let legacy = serde_json::json!({"relayUrl":"https://example.test","securityId":"A".repeat(32),
        "accessKey":"B".repeat(64),"pairingKey":"C".repeat(64)});
    save(1, legacy.to_string().into_bytes());
    save(2, pfx.to_vec());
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
