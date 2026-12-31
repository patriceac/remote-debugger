//! Windows credential protection and pinned controller identities. No cached
//! role or certificate can replace opening the current protected authority.
use base64::{Engine, engine::general_purpose::STANDARD};
use p256::elliptic_curve::subtle::ConstantTimeEq;
use p256::{
    ecdsa::{Signature, VerifyingKey, signature::Verifier},
    pkcs8::DecodePublicKey,
};
use sha2::{Digest, Sha256};
use x509_parser::prelude::{FromDer, X509Certificate};

/// A valid grant is bound to the binary that paired, even on reconnect.
pub(super) fn grant(saved: &str, token: &str, paired: &str, binary: &str) -> bool {
    if !rd_update_job::digest_id(token) || !rd_update_job::digest_id(binary) {
        return false;
    }
    let hash = format!("{:X}", Sha256::digest(token.as_bytes()));
    bool::from(saved.as_bytes().ct_eq(hash.as_bytes())) && paired.eq_ignore_ascii_case(binary)
}

pub(super) fn authorized_cert(data: &[u8], trusted: &str) -> bool {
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

/// Verify a fresh challenge against the pinned Windows controller authority.
/// The request never supplies its own verification key.
pub(crate) fn admin_proof(
    nonce: &str,
    target: &str,
    operation: &str,
    binary: &str,
    proof: &str,
) -> bool {
    matches!(operation, "admin.inspect" | "admin.checkNow")
        && verify(
            rd_device_proof::AUTHORITY,
            nonce,
            target,
            operation,
            binary,
            proof,
        )
}

fn verify(
    authority: &str,
    nonce: &str,
    target: &str,
    operation: &str,
    binary: &str,
    proof: &str,
) -> bool {
    if proof.len() != 88 {
        return false;
    }
    let (Ok(message), Ok(public), Ok(proof)) = (
        rd_controller::admin_message(nonce, target, operation, binary),
        STANDARD.decode(authority),
        STANDARD.decode(proof),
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

#[cfg(test)]
mod tests {
    use super::*;
    use p256::pkcs8::EncodePublicKey;
    #[test]
    fn a_reconnect_cannot_change_token_or_binary() {
        let token = "1".repeat(64);
        let digest = format!("{:X}", Sha256::digest(token.as_bytes()));
        let check = |t: &str, b: &str| grant(&digest, t, &"A".repeat(64), b);
        assert!(check(&token, &"A".repeat(64)));
        assert!(!check(&"2".repeat(64), &"A".repeat(64)));
        assert!(!check(&token, &"B".repeat(64)));
        assert!(!check(&token, ""));
    }
    #[test]
    fn signatures_are_bound_to_operation_target_nonce_and_binary() {
        use p256::ecdsa::{SigningKey, signature::Signer};
        let key = SigningKey::random(&mut rand_core::OsRng);
        let authority = STANDARD.encode(
            p256::PublicKey::from(key.verifying_key())
                .to_public_key_der()
                .unwrap()
                .as_bytes(),
        );
        let nonce = "a".repeat(64);
        let target = "B".repeat(64);
        let binary = "c".repeat(64);
        let op = "admin.inspect";
        let message = rd_controller::admin_message(&nonce, &target, op, &binary).unwrap();
        let sig: Signature = key.sign(message.as_bytes());
        let proof = STANDARD.encode(sig.to_bytes());
        let check = |n: &str, t: &str, o: &str, b: &str| verify(&authority, n, t, o, b, &proof);
        assert!(check(&nonce, &target, op, &binary));
        assert!(!check(&binary, &target, op, &binary));
        assert!(!check(&nonce, &nonce, op, &binary));
        assert!(!check(&nonce, &target, "admin.wake", &binary));
        assert!(!check(&nonce, &target, op, &target));
        assert!(!check(&nonce, &target, "session.end", &binary));
    }
}
