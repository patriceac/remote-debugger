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
// Public controller authority from MaintenanceAuthority in the managed client.
const AUTHORITY: &str = "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEsl7SJeEx4X++vk1jndocVn8NaUgENs8ubXHassqM3Ji9aibaf7etWfDRuvZpWs/JaJ2D33Q8R/omWooWhxR8HA==";

#[derive(Deserialize)]
struct Authorization {
    nonce: String,
    binary: String,
    proof: String,
    mobile: Option<Mobile>,
    discovery: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Mobile {
    public_key: String,
    expires_unix: u64,
    relay_binding: String,
    signature: String,
}

fn public_key(encoded: &str) -> Option<VerifyingKey> {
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
    group: &str,
    fingerprint: &str,
    authority: &VerifyingKey,
    now: u64,
) -> Option<Vec<u8>> {
    let a: Authorization = serde_json::from_slice(body).ok()?;
    if a.nonce != nonce
        || !is_hex(&a.binary, 64)
        || !is_hex(&a.discovery, 64)
        || a.discovery.bytes().any(|b| b.is_ascii_lowercase())
    {
        return None;
    }
    let mut payload =
        json!({"fingerprint":fingerprint,"mobile":a.mobile.is_some(),"discovery":a.discovery});
    let key = if let Some(phone) = a.mobile {
        if phone.relay_binding != group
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
        let fingerprint = p.identity.fingerprint();
        let Some(body) = authorization(
            request,
            nonce,
            &p.group_id,
            fingerprint,
            &authority,
            time.as_secs(),
        ) else {
            continue;
        };
        let nonce = nonce.clone();
        challenges.remove(&from);
        if !network.allowed(p, body).await || p.changed().is_some() {
            continue;
        }
        let response = json!({"nonce":nonce, "peer":{"name":p.name,"host":"","port":PORT,
            "fingerprint":fingerprint,"supportId":p.support_id(),"platform":""}});
        let _ = udp.send_to(response.to_string().as_bytes(), from).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::{SigningKey, signature::Signer};

    #[test]
    fn accepts_the_managed_controllers_wire_format() {
        // Use .NET's own ECDsa.SignData defaults and JsonSerializer Web options.
        // No key or identity from the installed application is involved.
        let output = std::process::Command::new("pwsh")
            .args(["-NoProfile", "-NonInteractive", "-Command", r#"
                using namespace System.Security.Cryptography
                using namespace System.Text
                using namespace System.Text.Json
                $ErrorActionPreference = 'Stop'
                $key = [ECDsa]::Create([ECCurve+NamedCurves]::nistP256)
                $target = [Convert]::ToHexString([SHA256]::HashData([Encoding]::UTF8.GetBytes('REMOTEDEBUGGER_DISCOVER_V2')))
                $message = "RemoteDebugger.UpdateAdmin.v1|$('A'*64)|$target|support.discover|$('B'*64)"
                $proof = $key.SignData([Encoding]::UTF8.GetBytes($message), [HashAlgorithmName]::SHA256)
                $wire = [Collections.Generic.Dictionary[string,string]]::new()
                $wire['nonce'] = 'A'*64
                $wire['binary'] = 'B'*64
                $wire['proof'] = [Convert]::ToBase64String($proof)
                $wire['discovery'] = 'C'*64
                [Convert]::ToBase64String($key.ExportSubjectPublicKeyInfo())
                [JsonSerializer]::Serialize($wire, $wire.GetType(), [JsonSerializerOptions]::Web)
            "#]).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let response = String::from_utf8(output.stdout).unwrap();
        let mut lines = response.lines();
        let key = public_key(lines.next().unwrap()).unwrap();
        let body = authorization(
            lines.next().unwrap().as_bytes(),
            &"A".repeat(64),
            &"D".repeat(64),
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
        let source = include_str!("../../../RemoteDebugger.Core/MaintenanceOrder.cs");
        assert!(source.split("#else").last().unwrap().contains(AUTHORITY));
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
                group,
                &binary,
                authority.verifying_key(),
                time,
            )
        };
        assert!(check(&request, &nonce, &group, 1).is_some());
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
