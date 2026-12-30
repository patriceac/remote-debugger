//! Signed application metadata shared by catalog listing and the interactive worker.
use base64::{Engine, engine::general_purpose::STANDARD};
use p256::{
    ecdsa::{Signature, VerifyingKey, signature::Verifier},
    pkcs8::DecodePublicKey,
};
use serde::{Deserialize, Serialize};
use std::io;

// Public verification key from RemoteDebugger.Core/MaintenanceOrder.cs.
const AUTHORITY: &str = "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEsl7SJeEx4X++vk1jndocVn8NaUgENs8ubXHassqM3Ji9aibaf7etWfDRuvZpWs/JaJ2D33Q8R/omWooWhxR8HA==";

pub(super) fn authority() -> io::Result<VerifyingKey> {
    let public = STANDARD.decode(AUTHORITY).map_err(|_| unverified())?;
    VerifyingKey::from_public_key_der(&public).map_err(|_| unverified())
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub version: String,
    pub kind: String,
    pub source: String,
    pub winget_id: String,
    pub publisher: String,
    pub publisher_sha256: String,
    pub sha256: String,
    pub size: u32,
    pub signature: String,
}

pub(super) fn label(s: &str, max: usize) -> bool {
    s.len() <= max
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'+' | b'-'))
}

pub(super) fn display_label(s: &str) -> bool {
    // Match CatalogEntry's UTF-16 char checks including format, bidi and line separators.
    !s.is_empty()
        && s.trim() == s
        && s.encode_utf16().count() <= 160
        && !s.chars().any(|c| {
            c.is_control()
                || matches!(c as u32,
        0x7c | 0xad | 0x600..=0x605 | 0x61c | 0x6dd | 0x70f | 0x890..=0x891 |
        0x8e2 | 0x180e | 0x200b..=0x200f | 0x2028..=0x202e | 0x2060..=0x2064 |
        0x2066..=0x206f | 0xfeff | 0xfff9..=0xfffb)
        })
}

fn hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'A'..=b'F'))
}

impl Entry {
    pub(super) fn verify(&self, key: &VerifyingKey) -> io::Result<()> {
        if self.signature.len() != 88 {
            return Err(unverified());
        }
        let bytes = STANDARD.decode(&self.signature).map_err(|_| unverified())?;
        let signature = Signature::from_slice(&bytes).map_err(|_| unverified())?;
        key.verify(self.message()?.as_bytes(), &signature)
            .map_err(|_| unverified())
    }

    pub(super) fn message(&self) -> io::Result<String> {
        if !hash(&self.sha256)
            || self.id != format!("app-{}", self.sha256.to_ascii_lowercase())
            || !label(&self.version, 48)
            || !display_label(&self.name)
            || !display_label(&self.publisher)
            || !hash(&self.publisher_sha256)
            || !(1..=512 * 1024 * 1024).contains(&self.size)
            || !matches!(self.kind.as_str(), "inno" | "msi" | "msix" | "nsis")
            || !(self.source == "file" && self.winget_id.is_empty()
                || self.source == "winget" && label(&self.winget_id, 128))
        {
            return Err(io::Error::other(
                "This application does not have a supported, verifiable installer.",
            ));
        }
        Ok(format!(
            "RemoteDebugger.Catalog.v1|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            self.id,
            self.name,
            self.version,
            self.kind,
            self.source,
            self.winget_id,
            self.publisher,
            self.publisher_sha256,
            self.sha256,
            self.size
        ))
    }
}

fn unverified() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "Unverified catalog entry.")
}
