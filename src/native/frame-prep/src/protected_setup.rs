//! Portable v1 setup and recovery files. KDF costs are fixed locally, never
//! supplied by the file. The profile ID is authenticated with the ciphertext.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
#[cfg(test)]
use serde::Serialize;

const FORMAT: &str = "RemoteDebugger.ProtectedSetup.v1";

mod activation;
pub(super) use activation::{Setup, activate, network_setup};

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize))]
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_invalid_lengths_before_running_argon2() {
        assert!(validated_profile(b"{}").is_none());
        assert!(validated_profile(&[0; 16385]).is_none());
        assert!(!profile("not-a-profile"));
        assert!(decode("AQIDBA==", 3).is_none());
    }
}
