//! Windows credential protection and pinned controller identities. No cached
//! role or certificate can replace opening the current protected authority.
use base64::{Engine, engine::general_purpose::STANDARD};
use p256::elliptic_curve::subtle::ConstantTimeEq;
use p256::{
    ecdsa::{
        Signature, SigningKey, VerifyingKey,
        signature::{Signer, Verifier},
    },
    pkcs8::{DecodePublicKey, EncodePrivateKey},
};
use rustls::pki_types::PrivatePkcs8KeyDer;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{io, path::Path};
use x509_parser::prelude::{FromDer, X509Certificate};
use zeroize::Zeroizing;

pub(super) type Emit = extern "system" fn(*const u8, usize) -> i32;

// The receiver takes a snapshot under its grant lock. Only an ordinary desktop
// session can rebind after its signed controller has been updated.
#[derive(Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Grant {
    Deny,
    Allow,
    Rebind,
    WrongBuild,
}

fn grant(facts: u32, saved: &[u8], token: &[u8], paired: &[u8], binary: &[u8]) -> Grant {
    const ENABLED: u32 = 1;
    const CURRENT: u32 = 2;
    const SAME_CONTROLLER: u32 = 4;
    const REQUIRED: u32 = ENABLED | CURRENT | SAME_CONTROLLER;
    if facts & REQUIRED != REQUIRED
        || !token.iter().all(u8::is_ascii_hexdigit)
        || !binary.iter().all(u8::is_ascii_hexdigit)
    {
        return Grant::Deny;
    }
    let hash = format!("{:X}", Sha256::digest(token));
    if !bool::from(saved.ct_eq(hash.as_bytes())) {
        return Grant::Deny;
    }
    if bool::from(paired.ct_eq(&binary.to_ascii_uppercase())) {
        Grant::Allow
    } else if facts & !REQUIRED != 0 {
        Grant::WrongBuild
    } else {
        Grant::Rebind
    }
}

/// # Safety
/// Each argument lends exactly 64 ASCII bytes for this call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_grant_check(
    facts: u32,
    saved: *const u8,
    token: *const u8,
    paired: *const u8,
    binary: *const u8,
) -> Grant {
    let [Some(a), Some(b), Some(c), Some(d)] =
        [saved, token, paired, binary].map(|p| unsafe { bytes(p, 64) })
    else {
        return Grant::Deny;
    };
    grant(facts, a, b, c, d)
}

/// # Safety
/// Caller keeps the buffer readable and immobile for the duration of the borrow.
pub(super) unsafe fn bytes<'a>(p: *const u8, n: usize) -> Option<&'a [u8]> {
    if n == 0 {
        return Some(&[]);
    }
    if p.is_null() || n > isize::MAX as usize {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts(p, n) })
}

/// # Safety
/// Buffers and result callback are borrowed synchronously for this call only.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_dpapi(
    op: i32,
    data: *const u8,
    len: usize,
    entropy: *const u8,
    size: usize,
    emit: Emit,
) -> i32 {
    let (Some(input), Some(binding)) =
        (unsafe { bytes(data, len) }, unsafe { bytes(entropy, size) })
    else {
        return 0;
    };
    if !(0..=3).contains(&op) {
        return 0;
    }
    match rd_controller::protect_data(input, binding, op & 1 != 0, op & 2 != 0) {
        Ok(value) => emit(value.as_ptr(), value.len()),
        Err(_) => 0,
    }
}

pub(super) fn admin_key(root: &Path, trusted: &str) -> io::Result<SigningKey> {
    if !root.is_absolute() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let der = rd_controller::read_protected(&root.join("update-admin.dpapi"))?;
    rd_controller::checked_authority(&der, trusted).map(SigningKey::from)
}

fn authorized_cert(data: &[u8], trusted: &str) -> bool {
    let Ok(([], certificate)) = X509Certificate::from_der(data) else {
        return false;
    };
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let validity = certificate.validity();
    validity.not_before.timestamp() <= now
        && now < validity.not_after.timestamp()
        && VerifyingKey::from_public_key_der(certificate.public_key().raw).is_ok()
        && STANDARD.encode(certificate.public_key().raw) == trusted
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Request {
    root: String,
    trusted: String,
    operation: String,
    nonce: String,
    target: String,
    binary: String,
    proof: String,
    certificate: String,
    relay: String,
    binding: String,
    security_id: String,
}

impl Request {
    fn message(&self) -> io::Result<String> {
        rd_controller::admin_message(&self.nonce, &self.target, &self.operation, &self.binary)
    }

    fn verify(&self) -> bool {
        if self.proof.len() > 256 {
            return false;
        }
        let (Ok(message), Ok(public), Ok(proof)) = (
            self.message(),
            STANDARD.decode(&self.trusted),
            STANDARD.decode(&self.proof),
        ) else {
            return false;
        };
        let (Ok(key), Ok(signature)) = (
            VerifyingKey::from_public_key_der(&public),
            Signature::from_slice(&proof),
        ) else {
            return false;
        };
        key.verify(message.as_bytes(), &signature).is_ok()
    }
}

fn query(op: i32, args: Request, emit: Emit) -> Option<i32> {
    let send = |data: &[u8]| emit(data.as_ptr(), data.len());
    let yes = |ok: bool| send(&[u8::from(ok)]);
    let root = Path::new(&args.root);
    let load = || admin_key(root, &args.trusted);
    Some(match op {
        0 => send(&rd_update_job::identity::receiver().ok()?),
        1 => yes(load().is_ok()),
        2 => {
            let signature: Signature = load().ok()?.sign(args.message().ok()?.as_bytes());
            send(&signature.to_bytes())
        }
        3 => yes(args.verify()),
        4 => yes(authorized_cert(
            &STANDARD.decode(&args.certificate).ok()?,
            &args.trusted,
        )),
        5 => {
            // Windows owns the short-lived X509Certificate2 key handle. Emit
            // both halves from one checked key so rotation cannot mix them.
            let der = p256::SecretKey::from(load().ok()?).to_pkcs8_der().ok()?;
            let cert =
                rd_controller::controller_certificate(&PrivatePkcs8KeyDer::from(der.as_bytes()))
                    .ok()?;
            let mut result =
                Zeroizing::new(Vec::with_capacity(4 + der.as_bytes().len() + cert.len()));
            result.extend_from_slice(&(der.as_bytes().len() as u32).to_le_bytes());
            result.extend_from_slice(der.as_bytes());
            result.extend_from_slice(cert.as_ref());
            send(&result)
        }
        6 => yes(matches!(
            args.operation.as_str(),
            "admin.inspect" | "admin.connect" | "admin.wake" | "admin.checkNow"
        )),
        7 => send(args.message().ok()?.as_bytes()),
        8 => yes(matches!(
            args.operation.as_str(),
            "support.discover" | "support.relay"
        ) && !args.relay.is_empty()
            && args.relay == args.binding),
        9 => send(rd_controller::device_fingerprint(root).ok()?.as_bytes()),
        10 => {
            rd_controller::Controller::reactivate(root, Some(&args.security_id), &|| false).ok()?;
            yes(true)
        }
        _ => return None,
    })
}

/// # Safety
/// Request and output callback remain valid until this synchronous call returns.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_identity(op: i32, data: *const u8, len: usize, emit: Emit) -> i32 {
    if len > 2 * 1024 * 1024 {
        return 0;
    }
    let Some(input) = (unsafe { bytes(data, len) }) else {
        return 0;
    };
    let Ok(args) = serde_json::from_slice(input) else {
        return 0;
    };
    query(op, args, emit).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::pkcs8::EncodePublicKey;
    #[test]
    fn grant_requires_current_identity_and_limits_rebinding() {
        let token = [b'1'; 64];
        let digest = format!("{:X}", Sha256::digest(token));
        let check = |facts, t: &[u8], b| grant(facts, digest.as_bytes(), t, &[b'A'; 64], &[b; 64]);
        assert_eq!(check(7, &token, b'a'), Grant::Allow);
        assert_eq!(check(7, &[b'2'; 64], b'A'), Grant::Deny);
        assert_eq!(check(3, &token, b'A'), Grant::Deny);
        assert_eq!(check(7, &token, b'B'), Grant::Rebind);
        for flag in [8, 16, 32, 64] {
            assert_eq!(check(7 | flag, &token, b'B'), Grant::WrongBuild);
        }
    }
    #[test]
    fn signatures_are_bound_to_operation_target_nonce_and_binary() {
        let key = SigningKey::random(&mut rand_core::OsRng);
        let mut args = Request {
            operation: "admin.connect".into(),
            nonce: "a".repeat(64),
            target: "B".repeat(64),
            binary: "c".repeat(64),
            trusted: STANDARD.encode(
                p256::PublicKey::from(key.verifying_key())
                    .to_public_key_der()
                    .unwrap()
                    .as_bytes(),
            ),
            ..Default::default()
        };
        let sig: Signature = key.sign(args.message().unwrap().as_bytes());
        args.proof = STANDARD.encode(sig.to_bytes());
        assert!(args.verify());
        for field in ["operation", "target", "nonce", "binary"] {
            let item = match field {
                "operation" => &mut args.operation,
                "target" => &mut args.target,
                "nonce" => &mut args.nonce,
                _ => &mut args.binary,
            };
            let before = std::mem::replace(
                item,
                if field == "operation" {
                    "admin.wake".into()
                } else {
                    "d".repeat(64)
                },
            );
            assert!(!args.verify());
            match field {
                "operation" => args.operation = before,
                "target" => args.target = before,
                "nonce" => args.nonce = before,
                _ => args.binary = before,
            }
        }
        args.operation = "session.end".into();
        assert!(args.message().is_err());
    }
}
