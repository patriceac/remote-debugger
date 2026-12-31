//! Portable v1 setup and recovery files. KDF costs are fixed locally, never
//! supplied by the file. The profile ID is authenticated with the ciphertext.
use crate::identity::{Emit, bytes};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

const FORMAT: &str = "RemoteDebugger.ProtectedSetup.v1";
const RECOVERY: &str = "RemoteDebugger.AdminRecovery.v1";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Recovery {
    kind: String,
    private_key: String,
    settings: serde_json::Value,
}

impl Drop for Recovery {
    fn drop(&mut self) {
        self.private_key.zeroize();
    }
}

// Keep the portable private key out of managed strings. A restore returns
// only DPAPI ciphertext, so the caller can validate the profile and pending
// setup before publishing either file.
fn backup(document: &[u8], password: &[u8], emit: Emit) -> Option<i32> {
    #[derive(Deserialize)]
    struct Backup {
        root: String,
        trusted: String,
        id: String,
        settings: serde_json::Value,
    }
    let args: Backup = serde_json::from_slice(document).ok()?;
    if !profile(&args.id) {
        return Some(-3);
    }
    let root = std::path::Path::new(&args.root);
    if !root.is_absolute() {
        return None;
    }
    let key = rd_controller::read_protected(&root.join("update-admin.dpapi")).ok()?;
    rd_controller::checked_authority(&key, &args.trusted).ok()?;
    let item = Recovery {
        kind: RECOVERY.into(),
        private_key: STANDARD.encode(&*key),
        settings: args.settings,
    };
    let mut plain = Zeroizing::new(Vec::with_capacity(8192));
    serde_json::to_writer(&mut *plain, &item).ok()?;
    if plain.len() > 8192 {
        return Some(-3);
    }
    let sealed = serde_json::to_vec(&seal(&plain, password, &args.id)?).ok()?;
    Some(emit(sealed.as_ptr(), sealed.len()))
}

fn restore(plain: &[u8], pin: &[u8], emit: Emit) -> Option<i32> {
    let Ok(item) = serde_json::from_slice::<Recovery>(plain) else {
        return Some(-2);
    };
    if item.kind != RECOVERY {
        return Some(-2);
    }
    let key = Zeroizing::new(STANDARD.decode(&item.private_key).ok()?);
    rd_controller::checked_authority(&key, std::str::from_utf8(pin).ok()?).ok()?;
    let protected = rd_controller::protect_data(&key, &[], true, false).ok()?;
    let result = serde_json::to_vec(
        &serde_json::json!({"protectedKey":STANDARD.encode(&*protected),"settings":item.settings}),
    )
    .ok()?;
    Some(emit(result.as_ptr(), result.len()))
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    format: String,
    profile_id: String,
    salt: String,
    nonce: String,
    ciphertext: String,
    tag: String,
}

fn profile(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn key(password: &[u8], salt: &[u8]) -> Option<LessSafeKey> {
    let params = Params::new(65536, 3, 1, Some(32)).ok()?;
    let mut secret = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password, salt, &mut *secret)
        .ok()?;
    Some(LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, &*secret).ok()?,
    ))
}

fn seal(plain: &[u8], password: &[u8], id: &str) -> Option<Envelope> {
    let rng = SystemRandom::new();
    let mut salt = [0; 16];
    let mut nonce = [0; 12];
    rng.fill(&mut salt).ok()?;
    rng.fill(&mut nonce).ok()?;
    let mut cipher = Zeroizing::new(plain.to_vec());
    let tag = key(password, &salt)?
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(format!("{FORMAT}|{id}").as_bytes()),
            &mut cipher,
        )
        .ok()?;
    Some(Envelope {
        format: FORMAT.into(),
        profile_id: id.into(),
        salt: STANDARD.encode(salt),
        nonce: STANDARD.encode(nonce),
        ciphertext: STANDARD.encode(&*cipher),
        tag: STANDARD.encode(tag),
    })
}

fn decode(value: &str, max: usize) -> Option<Vec<u8>> {
    if value.len() > max.div_ceil(3) * 4 {
        return None;
    }
    STANDARD
        .decode(value)
        .ok()
        .filter(|v| !v.is_empty() && v.len() <= max)
}

struct Validated {
    profile_id: String,
    salt: Vec<u8>,
    nonce: Vec<u8>,
    body: Vec<u8>,
    tag: Vec<u8>,
}

fn validate(document: &[u8]) -> Option<Validated> {
    if document.len() > 16384 {
        return None;
    }
    let env: Envelope = serde_json::from_slice(document).ok()?;
    if env.format != FORMAT || !profile(&env.profile_id) {
        return None;
    }
    let exact = |value: &str, n| decode(value, n).filter(|bytes| bytes.len() == n);
    Some(Validated {
        profile_id: env.profile_id,
        salt: exact(&env.salt, 16)?,
        nonce: exact(&env.nonce, 12)?,
        body: decode(&env.ciphertext, 8192)?,
        tag: exact(&env.tag, 16)?,
    })
}

pub(super) fn validated_profile(document: &[u8]) -> Option<String> {
    Some(validate(document)?.profile_id)
}

fn handle(op: i32, document: &[u8], input: &[u8], password: &[u8], emit: Emit) -> Option<i32> {
    let chars = std::str::from_utf8(password).ok()?.encode_utf16().count();
    if op == 3 {
        if !(16..=1024).contains(&chars) {
            return Some(-3);
        }
        return backup(document, password, emit);
    }
    if op == 0 {
        let id = std::str::from_utf8(document).ok()?;
        if !profile(id) || !(1..=8192).contains(&input.len()) || !(16..=1024).contains(&chars) {
            return Some(-3);
        }
        let data = serde_json::to_vec(&seal(input, password, id)?).ok()?;
        return Some(emit(data.as_ptr(), data.len()));
    }
    let Some(Validated {
        profile_id,
        salt,
        nonce,
        mut body,
        tag,
    }) = validate(document)
    else {
        return Some(-2);
    };
    if op == 2 {
        return Some(emit(body.as_ptr(), 0));
    }
    if !matches!(op, 1 | 4) || !(1..=1024).contains(&chars) {
        return None;
    }
    body.extend_from_slice(&tag);
    let mut body = Zeroizing::new(body);
    let plain = key(password, &salt)?
        .open_in_place(
            Nonce::try_assume_unique_for_key(&nonce).ok()?,
            Aad::from(format!("{FORMAT}|{profile_id}").as_bytes()),
            &mut body,
        )
        .ok()?;
    if op == 4 {
        return restore(plain, input, emit);
    }
    Some(emit(plain.as_ptr(), plain.len()))
}

// Pin the exact pending envelope through profile validation and publication.
// The callback receives only the validated settings and a DPAPI-wrapped key.
// A failed or interrupted restore must leave the pending file available.
fn activate(root: &[u8], trusted: &[u8], password: &[u8], publish: Emit) -> Option<i32> {
    use std::{
        fs::OpenOptions,
        io::Read,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        path::Path,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
        FileDispositionInfo, SetFileInformationByHandle,
    };
    let root = Path::new(std::str::from_utf8(root).ok()?);
    if !root.is_absolute() || rd_controller::is_admin(root) {
        return None;
    }
    let file = OpenOptions::new()
        .access_mode(FILE_GENERIC_READ | DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(root.join("admin.pending.rdadmin"))
        .ok()?;
    let mut document = vec![];
    (&file).take(16_385).read_to_end(&mut document).ok()?;
    let result = handle(4, &document, trusted, password, publish)?;
    if result != 1 || !rd_controller::is_admin(root) {
        return None;
    }
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: delete only the open, exclusively-held file validated above.
    let deleted = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            std::ptr::addr_of!(disposition).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    (deleted != 0).then_some(1)
}

/// # Safety
/// All three slices and the synchronous result callback are borrowed for this call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_protected_setup(
    op: i32,
    document: *const u8,
    len: usize,
    input: *const u8,
    size: usize,
    password: *const u8,
    count: usize,
    emit: Emit,
) -> i32 {
    if len > 65536 || size > 8192 || count > 4096 {
        return -3;
    }
    let (Some(document), Some(input), Some(password)) = (
        unsafe { bytes(document, len) },
        unsafe { bytes(input, size) },
        unsafe { bytes(password, count) },
    ) else {
        return 0;
    };
    if op == 4 {
        activate(document, input, password, emit).unwrap_or_default()
    } else {
        handle(op, document, input, password, emit).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    extern "system" fn forbidden(_: *const u8, _: usize) -> i32 {
        -99
    }
    #[test]
    fn invalid_pending_setup_is_preserved() {
        let root = std::env::temp_dir().join(format!("rd-pending-test-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("admin.pending.rdadmin");
        std::fs::write(&path, b"{}").unwrap();
        assert_eq!(
            activate(root.to_str().unwrap().as_bytes(), b"", b"", forbidden),
            None
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"{}");
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
    #[test]
    fn rejects_invalid_lengths_before_running_argon2() {
        assert_eq!(
            handle(0, b"not-a-profile", b"data", b"1234567890123456", forbidden),
            Some(-3)
        );
        assert_eq!(handle(2, b"{}", b"", b"", forbidden), Some(-2));
        assert!(decode(&"A".repeat(12_000), 8192).is_none());
    }
}
