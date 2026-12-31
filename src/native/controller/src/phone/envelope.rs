//! MobileEnrollment.v1 and MobileController.v2 interop. Only public profile
//! fields cross the wire. The optional credential signs one phone-provided key
//! for support-only use on the same relay for 90 days.
use super::{Candidate, Controller, LIFETIME, denied, invalid_phone, is_hex, public_key};
use crate::{discovery, preferences};
use base64::{Engine, engine::general_purpose::STANDARD};
use p256::{
    SecretKey,
    ecdh::diffie_hellman,
    ecdsa::{
        Signature, SigningKey, VerifyingKey,
        signature::{Signer, Verifier},
    },
    pkcs8::{
        EncodePrivateKey, EncodePublicKey,
        der::{Encode, asn1::OctetStringRef},
    },
};
use rcgen::{
    CertificateParams, CustomExtension, DistinguishedName, DnType, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, PublicKeyData, SignatureAlgorithm,
};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io;
use time::OffsetDateTime;
use tokio_rustls::rustls::pki_types::PrivatePkcs8KeyDer;
use zeroize::Zeroizing;

const FORMAT: &str = "RemoteDebugger.MobileEnrollment.v1";
const CREDENTIAL: &str = "RemoteDebugger.MobileController.v2";
const EXTENSION: &[u64] = &[1, 3, 6, 1, 4, 1, 57264, 45832, 1];
const MAX_BYTES: usize = 8192;

pub(super) fn create(
    owner: &Controller,
    phone: &Candidate,
    at: i64,
    control: bool,
) -> io::Result<Value> {
    owner.network.check()?;
    phone.check(control, at)?;
    let profile = &owner.network.profile;
    let computers = if control { computers(owner).ok() } else { None };
    let authority = profile.key()?;
    seal(
        &authority,
        phone,
        &profile.relay_url,
        &profile.group_id,
        at,
        control,
        computers,
    )
}

fn computers(owner: &Controller) -> io::Result<Vec<Value>> {
    let root = &owner.network.profile.root;
    let mut list = Vec::new();
    for peer in owner
        .cached()?
        .into_iter()
        .filter(|d| d.platform == "windows" && owner.may_manage(d))
    {
        let id = &peer.fingerprint;
        let wan = discovery::wan(root, id);
        let wake=preferences::get_wake(root,id).ok().flatten().map(|settings|
          json!({"macAddress":settings.mac_address,"destination":settings.destination,"port":settings.port}));
        let invitation = discovery::session_id(&peer.support_id).unwrap_or_default();
        let port = if peer.direct_port == 0 {
            45832
        } else {
            peer.direct_port
        };
        list.push(json!({"name":peer.name,"fingerprint":id,"host":peer.direct_host,
            "port":port,"invitation":invitation,"wanHost":wan.as_ref().map(|v|v.host.as_str()).unwrap_or(""),
            "wanPort":wan.as_ref().map_or(45832,|v|v.port),"wake":wake}));
    }
    Ok(list)
}

fn sign(key: &SecretKey, bytes: &[u8]) -> String {
    let signature: Signature = SigningKey::from(key).sign(bytes);
    STANDARD.encode(signature.to_bytes())
}
struct PhoneKey(Box<[u8]>);
impl PublicKeyData for PhoneKey {
    fn der_bytes(&self) -> &[u8] {
        &self.0
    }
    fn algorithm(&self) -> &'static SignatureAlgorithm {
        &PKCS_ECDSA_P256_SHA256
    }
}

fn certificate(
    authority: &SecretKey,
    signing: &str,
    credential: &Value,
    at: i64,
) -> io::Result<String> {
    let der = authority.to_pkcs8_der().map_err(|_| denied())?;
    let private = PrivatePkcs8KeyDer::from(der.as_bytes());
    let keys = KeyPair::from_pkcs8_der_and_sign_algo(&private, &PKCS_ECDSA_P256_SHA256)
        .map_err(|_| denied())?;
    let mut params = CertificateParams::default();
    params.distinguished_name = DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::CommonName, "RemoteDebugger Controller");
    let issuer = Issuer::new(params, keys);
    let mut params = CertificateParams::default();
    params.distinguished_name = DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::CommonName, "RemoteDebugger Mobile Controller");
    params.serial_number = Some(rand::random::<[u8; 16]>().to_vec().into());
    params.not_before =
        OffsetDateTime::from_unix_timestamp(at - 300).map_err(|_| invalid_phone())?;
    params.not_after =
        OffsetDateTime::from_unix_timestamp(at + LIFETIME).map_err(|_| invalid_phone())?;
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    // Match X509EnhancedKeyUsageExtension(clientAuth, critical: true).
    // rcgen's built-in EKU extension is noncritical.
    let mut eku = CustomExtension::from_oid_content(
        &[2, 5, 29, 37],
        vec![
            0x30, 0x0a, 0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x02,
        ],
    );
    eku.set_criticality(true);
    let json = serde_json::to_vec(credential)?;
    let ext = OctetStringRef::new(&json)
        .and_then(|v| v.to_der())
        .map_err(|_| invalid_phone())?;
    params.custom_extensions = vec![eku, CustomExtension::from_oid_content(EXTENSION, ext)];
    let subject = PhoneKey(public_key(signing)?.to_sec1_bytes());
    let cert = params.signed_by(&subject, &issuer).map_err(|_| denied())?;
    Ok(STANDARD.encode(cert.der()))
}

fn ephemeral() -> SecretKey {
    loop {
        let r = Zeroizing::new(rand::random::<[u8; 32]>());
        if let Ok(key) = SecretKey::from_slice(&*r) {
            return key;
        }
    }
}

fn seal(
    authority: &SecretKey,
    phone: &Candidate,
    url: &str,
    group: &str,
    at: i64,
    control: bool,
    computers: Option<Vec<Value>>,
) -> io::Result<Value> {
    phone.check(control, at)?;
    seal_for_keys(
        authority,
        (&phone.public_key, &phone.encryption_key),
        url,
        group,
        at,
        control,
        computers,
    )
}

/// Shared by the native pairing dialog and the Windows enrollment adapter.
/// Only public connection settings are accepted here.
pub fn seal_for_keys(
    authority: &SecretKey,
    (signing, encryption): (&str, &str),
    url: &str,
    group: &str,
    at: i64,
    control: bool,
    computers: Option<Vec<Value>>,
) -> io::Result<Value> {
    let receiver = public_key(encryption)?;
    if receiver == public_key(signing)? || !is_hex(group, 64) || at < 0 {
        return Err(denied());
    }
    let internet = json!({"relayUrl":url,"groupId":group});
    let expires = at.checked_add(LIFETIME).ok_or_else(invalid_phone)?;
    let mut contents = if control {
        let message = format!("{CREDENTIAL}|{signing}|{expires}|{group}");
        let credential = json!({"publicKey":signing,"expiresUnix":expires,"relayBinding":group,
            "signature":sign(authority,message.as_bytes())});
        let certificate = certificate(authority, signing, &credential, at)?;
        json!({"role":"controller","credential":credential,"certificate":certificate,"internet":internet,
            "computers":computers})
    } else {
        json!({"role":"receiver","expiresUnix":expires,"relayBinding":group,"internet":internet})
    };
    let context = format!("{FORMAT}|{signing}|{encryption}");
    loop {
        let mut data = Zeroizing::new(serde_json::to_vec(&contents)?);
        if data.len() < MAX_BYTES {
            let ephemeral = ephemeral();
            let public = STANDARD.encode(
                ephemeral
                    .public_key()
                    .to_public_key_der()
                    .map_err(|_| denied())?,
            );
            let shared = diffie_hellman(ephemeral.to_nonzero_scalar(), receiver.as_affine());
            // .NET DeriveKeyFromHash(SHA256, null, context).
            let key = Zeroizing::new(<[u8; 32]>::from(
                Sha256::new()
                    .chain_update(shared.raw_secret_bytes())
                    .chain_update(context.as_bytes())
                    .finalize(),
            ));
            let aes = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &*key).map_err(|_| denied())?);
            let nonce = rand::random::<[u8; 12]>();
            aes.seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(context.as_bytes()),
                &mut *data,
            )
            .map_err(|_| denied())?;
            let iv = STANDARD.encode(nonce);
            let ciphertext = STANDARD.encode(&*data);
            let message = format!("{FORMAT}|{public}|{iv}|{ciphertext}");
            let envelope = json!({"format":FORMAT,"ephemeralKey":public,"nonce":iv,"ciphertext":ciphertext,
                "signature":sign(authority,message.as_bytes())});
            if serde_json::to_vec(&envelope)?.len() <= MAX_BYTES {
                return Ok(envelope);
            }
        }
        // Like Windows setup, omit optional addresses for large fleets. Phones
        // synchronise the authoritative roster again after confirmed enrollment.
        if !control || contents["computers"].is_null() {
            return Err(invalid_phone());
        }
        contents["computers"] = Value::Null;
    }
}

/// Authenticate the delegated signing key, never the outer certificate alone.
pub fn verify_credential(credential: &Value, authority: &str, at: i64) -> io::Result<()> {
    let signing = credential["publicKey"].as_str().ok_or_else(denied)?;
    public_key(signing)?;
    let group = credential["relayBinding"]
        .as_str()
        .filter(|v| is_hex(v, 64))
        .ok_or_else(denied)?;
    let expires = credential["expiresUnix"].as_i64().ok_or_else(denied)?;
    if expires <= at || expires > at.saturating_add(LIFETIME + 300) {
        return Err(denied());
    }
    let encoded = credential["signature"]
        .as_str()
        .filter(|s| s.len() == 88)
        .ok_or_else(denied)?;
    let signature = Signature::from_slice(&STANDARD.decode(encoded).map_err(|_| denied())?)
        .map_err(|_| denied())?;
    let message = format!("{CREDENTIAL}|{signing}|{expires}|{group}");
    VerifyingKey::from(public_key(authority)?)
        .verify(message.as_bytes(), &signature)
        .map_err(|_| denied())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PhoneQr;
    use x509_parser::{
        der_parser::der::parse_der_octetstring,
        prelude::{FromDer, X509Certificate},
    };

    fn public(key: &SecretKey) -> String {
        STANDARD.encode(key.public_key().to_public_key_der().unwrap().as_bytes())
    }
    fn matched() -> Value {
        json!({"state":"matched","name":"Test phone","publicKey":public(&ephemeral()),"encryptionKey":public(&ephemeral()),
            "challenge":"F".repeat(64),"expiresUnix":super::super::now()+60})
    }
    #[test]
    fn delegation_binds_key_group_lifetime_and_authority() {
        let signer = ephemeral();
        let key = public(&ephemeral());
        let group = "F".repeat(64);
        let sig = sign(
            &signer,
            format!("{CREDENTIAL}|{key}|1000|{group}").as_bytes(),
        );
        let mut credential =
            json!({"publicKey":key,"relayBinding":group,"expiresUnix":1000,"signature":sig});
        assert!(verify_credential(&credential, &public(&signer), 999).is_ok());
        assert!(verify_credential(&credential, &public(&signer), 1000).is_err());
        assert!(verify_credential(&credential, &public(&ephemeral()), 999).is_err());
        credential["relayBinding"] = json!("A".repeat(64));
        assert!(verify_credential(&credential, &public(&signer), 999).is_err());
    }
    #[test]
    fn matched_challenge_binds_two_canonical_keys_and_the_requested_role() {
        let mut value = matched();
        let receiver = Candidate::parse(value.clone()).unwrap().unwrap();
        assert_eq!(receiver.digits().len(), 4);
        assert!(receiver.check(false, receiver.expires_unix - 1).is_ok());
        assert!(receiver.check(true, receiver.expires_unix - 1).is_err());
        assert!(receiver.check(false, receiver.expires_unix).is_err());
        value["controllerPairing"] = json!(true);
        assert!(
            Candidate::parse(value.clone())
                .unwrap()
                .unwrap()
                .check(true, receiver.expires_unix - 1)
                .is_ok()
        );
        for (key, bad) in [
            ("encryptionKey", value["publicKey"].clone()),
            ("publicKey", json!("A".repeat(124))),
            ("name", json!("Test\u{202e}phone")),
            ("challenge", json!("F".repeat(63))),
            ("state", json!("approved")),
        ] {
            let mut corrupted = value.clone();
            corrupted[key] = bad;
            assert!(Candidate::parse(corrupted).is_err());
        }
    }

    #[test]
    fn qr_quiet_zone_and_copy_limit() {
        let mut data = json!({"token":"1".repeat(64),"expiresUnix":super::super::now()+120});
        let scan = PhoneQr::parse(&data, None).unwrap();
        assert_eq!(scan.installer_link(), None);
        for i in 0..scan.side() {
            for j in 0..4 {
                assert!(
                    !scan.dark(i, j)
                        && !scan.dark(j, i)
                        && !scan.dark(i, scan.side() - 1 - j)
                        && !scan.dark(scan.side() - 1 - j, i)
                );
            }
        }
        let download = PhoneQr::parse(&data, Some("https://example.test/")).unwrap();
        assert_eq!(
            download.installer_link().unwrap(),
            format!("https://example.test/install#{}", "1".repeat(64))
        );
        data["expiresUnix"] = json!(super::super::now() - 1);
        assert!(PhoneQr::parse(&data, None).is_err());
    }

    #[test]
    fn phone_opens_signed_envelopes_with_only_the_requested_role() {
        let authority = ephemeral();
        let signing = public(&ephemeral());
        let exchange = ephemeral();
        let encryption = public(&exchange);
        let group = "A".repeat(64);
        let now = super::super::now();
        let expires = now + LIFETIME;
        let mut request = matched();
        request["publicKey"] = json!(signing);
        request["encryptionKey"] = json!(encryption);
        request["controllerPairing"] = json!(true);
        let phone = Candidate::parse(request).unwrap().unwrap();
        let context = format!("RemoteDebugger.MobileEnrollment.v1|{signing}|{encryption}");
        for (control, roster) in [
            (false, None),
            (true, Some("Test PC".to_owned())),
            (true, Some("Test PC".repeat(1200))),
        ] {
            let computers = roster.as_ref().map(|name| vec![json!({"name":name})]);
            let envelope = seal(
                &authority,
                &phone,
                "https://example.test",
                &group,
                now,
                control,
                computers,
            )
            .unwrap();
            let field = |key: &str| envelope[key].as_str().unwrap();
            assert_eq!(field("format"), "RemoteDebugger.MobileEnrollment.v1");
            assert!(serde_json::to_vec(&envelope).unwrap().len() <= 8192);
            let signed = ["format", "ephemeralKey", "nonce", "ciphertext"]
                .map(field)
                .join("|");
            let signature =
                Signature::from_slice(&STANDARD.decode(field("signature")).unwrap()).unwrap();
            VerifyingKey::from(authority.public_key())
                .verify(signed.as_bytes(), &signature)
                .unwrap();
            let sender = public_key(field("ephemeralKey")).unwrap();
            let shared = diffie_hellman(exchange.to_nonzero_scalar(), sender.as_affine());
            let key = Zeroizing::new(<[u8; 32]>::from(
                Sha256::new()
                    .chain_update(shared.raw_secret_bytes())
                    .chain_update(context.as_bytes())
                    .finalize(),
            ));
            let aes = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &*key).unwrap());
            let nonce = Nonce::try_assume_unique_for_key(&STANDARD.decode(field("nonce")).unwrap())
                .unwrap();
            let mut ciphertext = Zeroizing::new(STANDARD.decode(field("ciphertext")).unwrap());
            let payload = aes
                .open_in_place(nonce, Aad::from(context.as_bytes()), &mut ciphertext)
                .unwrap();
            let access: Value = serde_json::from_slice(payload).unwrap();
            assert_eq!(
                access["internet"],
                json!({"groupId":group,"relayUrl":"https://example.test"})
            );
            if !control {
                assert_eq!(access["role"], "receiver");
                assert_eq!(access["relayBinding"], group);
                assert_eq!(access["expiresUnix"], expires);
                for name in ["certificate", "credential", "computers"] {
                    assert!(access.get(name).is_none());
                }
                continue;
            }
            assert_eq!(access["role"], "controller");
            if roster.as_deref() == Some("Test PC") {
                assert_eq!(access["computers"], json!([{"name":"Test PC"}]));
            } else {
                assert!(access["computers"].is_null());
            }
            let der = STANDARD
                .decode(access["certificate"].as_str().unwrap())
                .unwrap();
            let (remaining, leaf) = X509Certificate::from_der(&der).unwrap();
            assert!(remaining.is_empty());
            assert_eq!(STANDARD.encode(leaf.public_key().raw), signing);
            assert_eq!(leaf.validity().not_after.timestamp(), expires);
            assert!(!leaf.basic_constraints().unwrap().unwrap().value.ca);
            let usage = leaf.extended_key_usage().unwrap().unwrap();
            assert!(
                usage.critical
                    && usage.value.client_auth
                    && !usage.value.server_auth
                    && !usage.value.any
            );
            let ext = leaf
                .extensions()
                .iter()
                .find(|e| e.oid.to_id_string() == "1.3.6.1.4.1.57264.45832.1")
                .unwrap();
            let (rest, encoded) = parse_der_octetstring(ext.value).unwrap();
            assert!(rest.is_empty());
            let member: Value = serde_json::from_slice(encoded.as_slice().unwrap()).unwrap();
            assert_eq!(member, access["credential"]);
            assert_eq!(member["publicKey"], signing);
            assert_eq!(member["expiresUnix"], expires);
            assert_eq!(member["relayBinding"], group);
            verify_credential(&member, &public(&authority), now).unwrap();
        }
    }
}
