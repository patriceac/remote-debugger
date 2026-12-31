use super::{
    Enrollment, PORT,
    profile::is_hex,
    relay::{Network, random},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use p256::{
    ecdsa::{Signature, VerifyingKey, signature::Verifier},
    pkcs8::{DecodePublicKey, EncodePublicKey},
};
use rd_device_proof::AUTHORITY;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io,
    net::SocketAddr,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::net::UdpSocket;

const QUERY: &[u8] = b"REMOTEDEBUGGER_DISCOVER_V2";

#[derive(Deserialize)]
struct Authorization {
    nonce: String,
    binary: String,
    proof: String,
    mobile: Option<Mobile>,
    discovery: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Mobile {
    public_key: String,
    expires_unix: u64,
    relay_binding: String,
    signature: String,
}

pub(super) fn public_key(encoded: &str) -> Option<VerifyingKey> {
    if encoded.len() != 124 {
        return None;
    }
    let bytes = STANDARD.decode(encoded).ok()?;
    let key = p256::PublicKey::from_public_key_der(&bytes).ok()?;
    (key.to_public_key_der().ok()?.as_bytes() == bytes).then(|| key.into())
}

fn verify(key: &VerifyingKey, proof: &str, message: String) -> Option<()> {
    if proof.len() != 88 {
        return None;
    }
    let signature = Signature::from_slice(&STANDARD.decode(proof).ok()?).ok()?;
    key.verify(message.as_bytes(), &signature).ok()
}

fn authorization(
    body: &[u8],
    nonce: &str,
    group: Option<&str>,
    fingerprint: &str,
    authority: &VerifyingKey,
    now: u64,
) -> Option<Vec<u8>> {
    let a: Authorization = serde_json::from_slice(body).ok()?;
    if a.nonce != nonce
        || !is_hex(&a.binary, 64)
        || (group.is_some()
            && !a.discovery.as_ref().is_some_and(|ticket| {
                is_hex(ticket, 64) && !ticket.bytes().any(|b| b.is_ascii_lowercase())
            }))
    {
        return None;
    }
    let mut payload =
        json!({"fingerprint":fingerprint,"mobile":a.mobile.is_some(),"discovery":a.discovery});
    let key = if let Some(phone) = a.mobile {
        if phone.relay_binding != group?
            || phone.expires_unix <= now
            || phone.expires_unix - now > 90 * 86400 + 300
        {
            return None;
        }
        verify(
            authority,
            &phone.signature,
            format!(
                "RemoteDebugger.MobileController.v2|{}|{}|{}",
                phone.public_key, phone.expires_unix, phone.relay_binding
            ),
        )?;
        let key = public_key(&phone.public_key)?;
        payload["controllerKeySha256"] = format!(
            "{:X}",
            Sha256::digest(STANDARD.decode(&phone.public_key).ok()?)
        )
        .into();
        key
    } else {
        *authority
    };
    verify(
        &key,
        &a.proof,
        format!(
            "RemoteDebugger.UpdateAdmin.v1|{nonce}|{:X}|support.discover|{}",
            Sha256::digest(QUERY),
            a.binary.to_ascii_uppercase()
        ),
    )?;
    serde_json::to_vec(&payload).ok()
}

pub(super) async fn serve(udp: UdpSocket, network: &Network, p: &Enrollment) -> io::Result<()> {
    respond(
        udp,
        &p.name,
        p.identity.fingerprint(),
        Some((network, p)),
        || p.changed().is_none(),
    )
    .await
}

/// A code-paired LAN receiver has no relay enrollment. It still requires a
/// signed discovery proof, and cannot accept mobile delegation without a group.
pub async fn discover_local(
    udp: UdpSocket,
    name: &str,
    fingerprint: &str,
    enabled: impl Fn() -> bool,
) -> io::Result<()> {
    respond(udp, name, fingerprint, None, enabled).await
}

async fn respond(
    udp: UdpSocket,
    name: &str,
    fingerprint: &str,
    private: Option<(&Network, &Enrollment)>,
    enabled: impl Fn() -> bool,
) -> io::Result<()> {
    let authority = public_key(AUTHORITY).ok_or(io::ErrorKind::InvalidData)?;
    let mut challenges = HashMap::<SocketAddr, (String, Instant)>::new();
    let mut buffer = [0; 2049];
    loop {
        let (size, from) = match udp.recv_from(&mut buffer).await {
            Ok((n, _)) if n > 2048 => continue,
            Ok(packet) => packet,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionRefused
                ) || e.raw_os_error() == Some(10040) =>
            {
                continue;
            } // WSAEMSGSIZE
            Err(e) => return Err(e),
        };
        if !enabled() {
            return Ok(());
        }
        let request = &buffer[..size];
        let now = Instant::now();
        if request == QUERY {
            challenges.retain(|_, (_, expiry)| *expiry > now);
            if challenges.len() >= 128 {
                continue;
            }
            let nonce: String = random::<32>()?.iter().map(|b| format!("{b:02X}")).collect();
            let reply = json!({"nonce":nonce}).to_string();
            challenges.insert(from, (nonce, now + Duration::from_secs(10)));
            let _ = udp.send_to(reply.as_bytes(), from).await;
            continue;
        }
        let Some((nonce, expires)) = challenges.get(&from) else {
            continue;
        };
        if *expires <= now {
            continue;
        }
        let Ok(time) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            continue;
        };

        let Some(body) = authorization(
            request,
            nonce,
            private.map(|(_, p)| p.group_id.as_str()),
            fingerprint,
            &authority,
            time.as_secs(),
        ) else {
            continue;
        };
        let nonce = nonce.clone();
        challenges.remove(&from);
        let support_id = if let Some((network, p)) = private {
            if !network.allowed(p, body).await {
                continue;
            }
            p.support_id()
        } else {
            String::new()
        };
        if !enabled() {
            return Ok(());
        }
        let response = json!({"nonce":nonce, "peer":{"name":name,"host":"","port":PORT,
            "fingerprint":fingerprint,"supportId":support_id,"platform":""}});
        let _ = udp.send_to(response.to_string().as_bytes(), from).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::{SigningKey, signature::Signer};

    #[test]
    fn accepts_the_existing_windows_discovery_wire_format() {
        // Recorded from a disposable Windows P-256 key. Only the public key
        // and its signature survive, no external process or live trust store.
        let key = public_key("MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEvPax1/1KNjtdBY4nu9oGW28pOSIks9WSiml3uphsPOGsKO4UN9Iq6pKr4LefJMaJzlo2Eg+T0P8dTVBEG8YX1w==").unwrap();
        let request = json!({"nonce":"A".repeat(64), "binary":"B".repeat(64),
            "proof":"9NjyWSfULjqR2gFhgugpUjc6uueUVe1rKlXLqSFZp4UMXz2I6klZrM8ezFrTKtMYsJyWzOmI7U2ap/XPY1ACTA==", "discovery":"C".repeat(64)});
        let body = authorization(
            &serde_json::to_vec(&request).unwrap(),
            &"A".repeat(64),
            Some(&"D".repeat(64)),
            &"E".repeat(64),
            &key,
            1,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            json!({"fingerprint":"E".repeat(64),"mobile":false,"discovery":"C".repeat(64)})
        );
    }

    #[test]
    fn authorized_discovery_is_bound_to_challenge_and_current_mobile_delegation() {
        assert!(public_key(AUTHORITY).is_some());
        // Disposable test keys, independent of any installed controller.
        let authority = SigningKey::from_slice(&[1; 32]).unwrap();
        let phone = SigningKey::from_slice(&[2; 32]).unwrap();
        let sign = |key: &SigningKey, msg: &str| {
            let signature: Signature = key.sign(msg.as_bytes());
            STANDARD.encode(signature.to_bytes())
        };
        let nonce = "A".repeat(64);
        let binary = "B".repeat(64);
        let group = "C".repeat(64);
        let query = format!(
            "RemoteDebugger.UpdateAdmin.v1|{nonce}|{:X}|support.discover|{binary}",
            Sha256::digest(QUERY)
        );
        let mut request = json!({"nonce":nonce,"binary":binary,"proof":sign(&authority,&query),"discovery":"D".repeat(64)});
        let check = |value: &serde_json::Value, nonce: &str, group: &str, time| {
            authorization(
                value.to_string().as_bytes(),
                nonce,
                Some(group),
                &binary,
                authority.verifying_key(),
                time,
            )
        };
        assert!(check(&request, &nonce, &group, 1).is_some());
        let local = |v: &serde_json::Value| {
            authorization(
                v.to_string().as_bytes(),
                &nonce,
                None,
                &binary,
                authority.verifying_key(),
                1,
            )
        };
        request["discovery"] = serde_json::Value::Null;
        assert!(local(&request).is_some());
        assert!(check(&request, &nonce, &group, 1).is_none());
        request["discovery"] = "D".repeat(64).into();
        assert!(check(&request, &binary, &group, 1).is_none());
        request["proof"] = sign(&phone, &query).into();
        assert!(check(&request, &nonce, &group, 1).is_none());
        let key = STANDARD.encode(
            p256::PublicKey::from(phone.verifying_key())
                .to_public_key_der()
                .unwrap()
                .as_bytes(),
        );
        let message = format!("RemoteDebugger.MobileController.v2|{key}|1000|{group}");
        request["mobile"] = json!({"publicKey":key,"relayBinding":group,"expiresUnix":1000,"signature":sign(&authority,&message)});
        assert!(local(&request).is_none());
        let body = check(&request, &nonce, &group, 1).unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["mobile"], true);
        assert!(is_hex(payload["controllerKeySha256"].as_str().unwrap(), 64));
        assert!(check(&request, &nonce, &group, 1000).is_none());
        assert!(check(&request, &nonce, &binary, 1).is_none());
        request["discovery"] = "D".to_lowercase().repeat(64).into();
        assert!(check(&request, &nonce, &group, 1).is_none());
    }
}
