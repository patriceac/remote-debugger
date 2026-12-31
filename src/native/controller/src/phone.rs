//! User-initiated Android pairing. The UI can display a challenge, but cannot
//! manufacture a match, change its keys, or grant a role the phone did not offer.
mod envelope;
pub use envelope::{seal_for_keys, verify_credential};

use super::{Controller, denied, invalid, is_hex, session};
use base64::{Engine, engine::general_purpose::STANDARD};
use p256::{
    PublicKey,
    pkcs8::{DecodePublicKey, EncodePublicKey},
};
use qrcodegen::{QrCode, QrCodeEcc, QrSegment, Version};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use time::OffsetDateTime;
use zeroize::Zeroizing;

const LIFETIME: i64 = 90 * 86400;
const QUIET: i32 = 4;
fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}
fn invalid_phone() -> io::Error {
    invalid("Invalid phone pairing response.")
}

/// Rasterise the complete module matrix including the four-module quiet zone.
/// Only an installer link can ever be copied as text.
pub struct PhoneQr {
    code: QrCode,
    installer: Option<Zeroizing<String>>,
    expires: i64,
}
impl PhoneQr {
    fn parse(value: &Value, install: Option<&str>) -> io::Result<Self> {
        let (token, expires) = invitation(value)?;
        let text = Zeroizing::new(match install {
            Some(url) => format!("{}/install#{token}", url.trim_end_matches('/')),
            None => format!("RDPAIR1:{token}"),
        });
        // Keep the shipped generator's exact M error-correction level.
        let code = QrCode::encode_segments_advanced(
            &QrSegment::make_segments(&text),
            QrCodeEcc::Medium,
            Version::MIN,
            Version::MAX,
            None,
            false,
        )
        .map_err(|_| invalid_phone())?;
        Ok(Self {
            code,
            installer: install.map(|_| text),
            expires,
        })
    }
    pub fn remaining(&self) -> i64 {
        self.expires.saturating_sub(now()).max(0)
    }
    pub fn side(&self) -> i32 {
        self.code.size() + QUIET * 2
    }
    pub fn dark(&self, x: i32, y: i32) -> bool {
        self.code
            .get_module(x.saturating_sub(QUIET), y.saturating_sub(QUIET))
    }
    pub fn installer_link(&self) -> Option<&str> {
        if self.remaining() <= 0 {
            return None;
        }
        self.installer.as_ref().map(|s| s.as_str())
    }
}

pub fn invitation(value: &Value) -> io::Result<(&str, i64)> {
    let token = value["token"]
        .as_str()
        .filter(|t| is_hex(t, 64))
        .ok_or_else(invalid_phone)?;
    let expires = value["expiresUnix"]
        .as_i64()
        .filter(|&t| t > now())
        .ok_or_else(invalid_phone)?;
    Ok((token, expires))
}

pub fn valid_code(code: &str) -> bool {
    code.len() == 6 && code.bytes().all(|c| c.is_ascii_digit())
}

pub fn verification_digits(public: &str, encryption: &str, challenge: &str) -> String {
    let data = format!("RD.Pair.1|{public}|{encryption}|{challenge}");
    let hash = Sha256::digest(data.as_bytes());
    let number = u32::from_be_bytes([hash[0], hash[1], hash[2], hash[3]]) % 10000;
    format!("{number:04}")
}

/// Validate the relay message before the Windows dialog displays a match.
pub fn parse_match(value: Value) -> io::Result<Value> {
    Ok(match Candidate::parse(value)? {
        None => Value::Null,
        Some(p) => {
            json!({"name":p.name,"phone":{"publicKey":p.public_key,"encryptionKey":p.encryption_key},
            "challenge":p.challenge,"expiresUnix":p.expires_unix,"controllerPairing":p.controller_pairing})
        }
    })
}

pub fn check_role(expires: i64, offered: bool, controller: bool, at: i64) -> io::Result<()> {
    if expires <= at {
        return Err(io::ErrorKind::NotFound.into());
    }
    if controller && !offered {
        return Err(denied());
    }
    Ok(())
}

struct Attempt {
    controller: Controller,
    installer: bool,
    secret: Zeroizing<String>,
    closed: AtomicBool,
    approving: AtomicBool,
}
#[derive(Clone)]
pub struct PhonePairing(Arc<Attempt>);

impl Controller {
    /// Allocating an attempt never contacts the relay. The owner must start an
    /// invitation explicitly and cancel the outstanding attempt on dialog exit.
    pub fn phone_pairing(&self, installer: bool) -> PhonePairing {
        PhonePairing(Arc::new(Attempt {
            controller: self.clone(),
            installer,
            secret: Zeroizing::new(hex::encode_upper(rand::random::<[u8; 32]>())),
            closed: AtomicBool::new(false),
            approving: AtomicBool::new(false),
        }))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Candidate {
    name: String,
    public_key: String,
    encryption_key: String,
    challenge: String,
    expires_unix: i64,
    #[serde(default)]
    controller_pairing: bool,
}
fn public_key(text: &str) -> io::Result<PublicKey> {
    if text.len() != 124 {
        return Err(invalid_phone());
    }
    let bytes = STANDARD.decode(text).map_err(|_| invalid_phone())?;
    let key = PublicKey::from_public_key_der(&bytes).map_err(|_| invalid_phone())?;
    if STANDARD.encode(key.to_public_key_der().map_err(|_| invalid_phone())?) != text {
        return Err(invalid_phone());
    }
    Ok(key)
}

impl Candidate {
    fn parse(value: Value) -> io::Result<Option<Self>> {
        match value["state"].as_str() {
            Some("waiting") => return Ok(None),
            Some("matched") => {}
            _ => return Err(invalid_phone()),
        }
        let p: Self = serde_json::from_value(value).map_err(|_| invalid_phone())?;
        if !is_hex(&p.challenge, 64)
            || p.name.trim().is_empty()
            || p.name.encode_utf16().count() > 64
            || p.name.chars().any(|c| {
                c.is_control() || matches!(c,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            })
            || public_key(&p.public_key)? == public_key(&p.encryption_key)?
        {
            return Err(invalid_phone());
        }
        Ok(Some(p))
    }
    fn digits(&self) -> String {
        verification_digits(&self.public_key, &self.encryption_key, &self.challenge)
    }
    fn check(&self, controller: bool, at: i64) -> io::Result<()> {
        check_role(self.expires_unix, self.controller_pairing, controller, at)
    }
}
/// A relay match is intentionally immutable and inseparable from the invitation
/// that supplied it. Polling, scanning and entering a code never approve it.
#[derive(Clone)]
pub struct PhoneMatch(Arc<(PhonePairing, Candidate)>);
impl PhoneMatch {
    pub fn name(&self) -> &str {
        &self.0.1.name
    }
    pub fn digits(&self) -> String {
        self.0.1.digits()
    }
    pub fn offers_controller(&self) -> bool {
        self.0.1.controller_pairing
    }
    pub fn expired(&self) -> bool {
        self.0.1.expires_unix <= now()
    }

    /// Invoke only in response to the visible Confirm action. The receiver
    /// role is the default and does not receive a controller certificate.
    pub fn confirm(&self, controller: bool) -> io::Result<()> {
        let (pair, phone) = self.0.as_ref();
        pair.check()?;
        phone.check(controller, now())?;
        let tx = &pair.0;
        if tx.approving.swap(true, Ordering::AcqRel) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let result = (|| {
            let at = now();
            let envelope = envelope::create(&tx.controller, phone, at, controller)?;
            pair.check()?;
            phone.check(controller, now())?;
            let reply=pair.post("approve",json!({
                "secret": tx.secret.as_str(),"challenge":phone.challenge,"envelope":envelope,
                "controller":controller,"controllerExpiresUnix":if controller {at+LIFETIME} else {0},
            }))?;
            if reply["ok"] != true || controller && reply["controller"] != true {
                return Err(invalid_phone());
            }
            tx.closed.store(true, Ordering::Release);
            Ok(())
        })();
        tx.approving.store(false, Ordering::Release);
        result
    }
}
impl PhonePairing {
    fn check(&self) -> io::Result<()> {
        if self.0.installer || self.0.closed.load(Ordering::Acquire) {
            return Err(denied());
        }
        Ok(())
    }
    fn machine() -> io::Result<String> {
        std::env::var("COMPUTERNAME")
            .ok()
            .filter(|s| {
                !s.trim().is_empty()
                    && s.encode_utf16().count() <= 64
                    && !s.chars().any(char::is_control)
            })
            .ok_or_else(invalid_phone)
    }
    fn post(&self, action: &str, request: Value) -> io::Result<Value> {
        let tx = &self.0;
        let body = serde_json::to_vec(&request)?;
        tx.controller.runtime.block_on(async {
            tokio::select! {
                biased;
                _=session::cancelled(&tx.closed)=>Err(io::ErrorKind::Interrupted.into()),
                response=tx.controller.network.phone_post(action,body)=>response,
            }
        })
    }
    pub fn invite(&self) -> io::Result<PhoneQr> {
        if self.0.installer {
            let url = &self.0.controller.network.profile.relay_url;
            PhoneQr::parse(&self.post("installer", json!({}))?, Some(url))
        } else {
            self.check()?;
            PhoneQr::parse(
                &self.post(
                    "invite",
                    json!({"secret":self.0.secret.as_str(),"name":Self::machine()?}),
                )?,
                None,
            )
        }
    }
    pub fn poll(&self) -> io::Result<Option<PhoneMatch>> {
        self.check()?;
        let response = self.post("poll", json!({"secret":self.0.secret.as_str()}))?;
        Ok(Candidate::parse(response)?.map(|phone| PhoneMatch(Arc::new((self.clone(), phone)))))
    }
    pub fn claim(&self, code: &str) -> io::Result<PhoneMatch> {
        self.check()?;
        if !valid_code(code) {
            return Err(invalid("Expected six digits."));
        }
        let result = self.post(
            "claim",
            json!({"secret":self.0.secret.as_str(),"name":Self::machine()?,"code":code}),
        )?;
        if result["ok"] != true {
            return Err(invalid_phone());
        }
        self.poll()?.ok_or_else(invalid_phone)
    }
    /// Stop locally first. The desktop calls this on close/renew and sends the
    /// best-effort cancellation off the UI thread. Installer links expire on the relay.
    pub fn cancel(self) {
        let tx = &self.0;
        if tx.closed.swap(true, Ordering::AcqRel)
            || tx.installer
            || tx.approving.load(Ordering::Acquire)
        {
            return;
        }
        std::thread::spawn(move || {
            let tx = &self.0;
            if let Ok(body) = serde_json::to_vec(&json!({"secret":tx.secret.as_str()})) {
                let _ = tx
                    .controller
                    .runtime
                    .block_on(tx.controller.network.phone_post("cancel", body));
            }
        });
    }
}
