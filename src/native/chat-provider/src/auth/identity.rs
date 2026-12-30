use super::{ISSUER, URL_SAFE_NO_PAD};
use crate::{Error, Result};
use base64::Engine;
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use serde::Deserialize;
use zeroize::Zeroizing;

#[derive(Deserialize)]
struct Header {
    alg: String,
    kid: String,
    crit: Option<Vec<String>>,
}
#[derive(Deserialize)]
struct Keys {
    keys: Vec<Key>,
}
#[derive(Deserialize)]
struct Key {
    kid: Option<String>,
    kty: String,
    alg: Option<String>,
    r#use: Option<String>,
    n: Option<String>,
    e: Option<String>,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    Single(String),
    Many(Vec<String>),
}
#[derive(Deserialize)]
pub(super) struct Claims {
    pub sub: String,
    pub email: Option<String>,
    iss: String,
    nonce: String,
    exp: i64,
    nbf: Option<i64>,
    aud: Audience,
    azp: Option<String>,
}

fn decode(value: &str) -> Result<Zeroizing<Vec<u8>>> {
    URL_SAFE_NO_PAD
        .decode(value)
        .map(Zeroizing::new)
        .map_err(|_| Error::SignIn)
}

pub(super) fn verify(id: &str, keys: &[u8], client: &str, nonce: &str) -> Result<Claims> {
    let (signed, signature) = id.rsplit_once('.').ok_or(Error::SignIn)?;
    let (header, body) = signed.split_once('.').ok_or(Error::SignIn)?;
    let header: Header = serde_json::from_slice(&decode(header)?).map_err(|_| Error::SignIn)?;
    if header.alg != "RS256" || header.kid.is_empty() || header.crit.is_some_and(|c| !c.is_empty())
    {
        return Err(Error::SignIn);
    }
    let known: Keys = serde_json::from_slice(keys).map_err(|_| Error::SignIn)?;
    let mut candidates = known.keys.iter().filter(|k| {
        k.kid.as_ref() == Some(&header.kid)
            && k.kty == "RSA"
            && k.alg.as_deref().is_none_or(|a| a == "RS256")
            && k.r#use.as_deref().is_none_or(|u| u == "sig")
    });
    let key = candidates.next().ok_or(Error::SignIn)?;
    if candidates.next().is_some() {
        return Err(Error::SignIn);
    }
    let n = decode(key.n.as_deref().ok_or(Error::SignIn)?)?;
    let e = decode(key.e.as_deref().ok_or(Error::SignIn)?)?;
    RsaPublicKeyComponents {
        n: n.as_slice(),
        e: e.as_slice(),
    }
    .verify(
        &RSA_PKCS1_2048_8192_SHA256,
        signed.as_bytes(),
        &decode(signature)?,
    )
    .map_err(|_| Error::SignIn)?;
    let claims: Claims = serde_json::from_slice(&decode(body)?).map_err(|_| Error::SignIn)?;
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let audience = match &claims.aud {
        Audience::Single(id) => id == client,
        Audience::Many(ids) => {
            ids.iter().any(|id| id == client)
                && (ids.len() == 1 || claims.azp.as_deref() == Some(client))
        }
    };
    if claims.iss != ISSUER
        || claims.nonce != nonce
        || claims.sub.trim().is_empty()
        || claims.exp <= now
        || claims.nbf.is_some_and(|nbf| nbf > now)
        || !audience
        || claims.azp.as_deref().is_some_and(|id| id != client)
    {
        return Err(Error::SignIn);
    }
    Ok(claims)
}

#[cfg(test)]
mod tests {
    use super::*;
    // Synthetic identity signed offline with a disposable key. No private key,
    // real account, access token or provider traffic is involved.
    const SAMPLE: &str = "eyJhbGciOiJSUzI1NiIsImtpZCI6Im9mZmxpbmUtZml4dHVyZSJ9.eyJpc3MiOiJodHRwczovL2F1dGgub3BlbmFpLmNvbSIsIm5vbmNlIjoiZml4dHVyZS1ub25jZSIsInN1YiI6ImZpeHR1cmUtc3ViIiwiYXVkIjpbImZpeHR1cmUtY2xpZW50Iiwib3RoZXIiXSwiYXpwIjoiZml4dHVyZS1jbGllbnQiLCJleHAiOjQxMDI0NDQ4MDAsIm5iZiI6MTAwMCwiZW1haWwiOiJmaXh0dXJlQGV4YW1wbGUuaW52YWxpZCJ9.t0a88rJMZPbTNJn3wPajmczjUigpfx8ZLI4ceCXy4DSMUQwjkVTovjSG5l4UtuvRPA_PDEPrJNK9TCJSVW0IGhGZLVLLUBPDHFd19Wqm_l865sIqZNjELhFLrG7Mo9bZFXns6g19fPiNDw25GcbRz9PMH2bOZVUorcl-D1FFhiI1PbJuzewPhSvP9sE-eqPxpAx0AvRAS5w8qcfDzvZiuWRz3bqh6xKT-JkKnLkkovBzBTyosWG40ot8bO5gr1TTSB5pV5BJo3s5ZJz42oVKCn6vLofPM_M6ToXHe0lokJPHTmI6WP-6tRS24oiUFUc5Ycsq3wEbeZWvv13WE6zLbQ";
    const KEYS:&[u8]=br#"{"keys":[{"kid":"offline-fixture","kty":"RSA","n":"x1_taulKOGewLj5HmHqpAuE5bU-yS3Y0Qw0kLpSMqM-x5EQu-lM0keOScHgL-6h_wbe2PwVIMibhsdfJ0QCBDEnGcY4WumEMzYuUu8bKGprRLWcj9yWasOkVR5FxT3doUkXpS4nHlgs0TrQsrMufWiXEz3mqq_2h4bH3EQTlssKDgqb14t9e2E0DZR1N9MGnlp4CS9-ViIsDzTp3kbFJbYsx9Mhg2YBLrgQNUMsVHlY-Hij3keInO4i1VP8fV09XAqEcDXtKVQRYaX6RD0XsaUJgMq7hcip8WVBQseJHo7JHuFPpS1Fo8DRFi_p-8AawYpIJEWiy4CADTDcUfXVqrQ","e":"AQAB"}]}"#;
    #[test]
    fn signed_reply_must_match_the_selected_client_nonce_and_key() {
        let claims = verify(SAMPLE, KEYS, "fixture-client", "fixture-nonce").unwrap();
        assert_eq!(claims.sub, "fixture-sub");
        assert!(verify(SAMPLE, KEYS, "other", "fixture-nonce").is_err());
        assert!(verify(SAMPLE, KEYS, "fixture-client", "different-nonce").is_err());
        assert!(verify(SAMPLE, br#"{"keys":[]}"#, "fixture-client", "fixture-nonce").is_err());
        let mut bad = SAMPLE.to_owned();
        let at = bad.rfind('.').unwrap() + 1;
        bad.replace_range(at..at + 1, if &bad[at..at + 1] == "A" { "B" } else { "A" });
        assert!(verify(&bad, KEYS, "fixture-client", "fixture-nonce").is_err());
    }
}
