//! Mutual TLS for direct and relayed receiver connections. The controller must
//! prove possession of a currently trusted key before pairing is even offered.
use base64::{Engine, engine::general_purpose::STANDARD};
use rd_controller::{AUTHORITY, phone};
use rd_device_proof::Identity;
use rustls::{
    CertificateError, DigitallySignedStruct, DistinguishedName, Error, ServerConfig,
    SignatureAlgorithm, SignatureScheme,
    client::danger::HandshakeSignatureValid,
    crypto::{self, WebPkiSupportedAlgorithms},
    pki_types::{CertificateDer, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
    sign::{CertifiedKey, Signer, SigningKey, SingleCertAndKey},
};
use serde_json::Value;
use std::{fmt, io, sync::Arc};
use tokio_rustls::TlsAcceptor;
use x509_parser::{
    der_parser::der::parse_der_octetstring,
    prelude::{FromDer, X509Certificate},
};

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Controller {
    Windows,
    Mobile { key: String, expires: i64 },
}

impl Controller {
    pub fn mobile(&self) -> Option<&str> {
        match self {
            Self::Mobile { key, .. } => Some(key),
            Self::Windows => None,
        }
    }

    pub fn from_leaf(der: &[u8], group: Option<&str>) -> Option<Self> {
        if crate::identity::authorized_cert(der, AUTHORITY) {
            return Some(Self::Windows);
        }
        let group = group?;
        let ([], cert) = X509Certificate::from_der(der).ok()? else {
            return None;
        };
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        if now < cert.validity().not_before.timestamp()
            || now >= cert.validity().not_after.timestamp()
        {
            return None;
        }
        let mut credentials = cert
            .extensions()
            .iter()
            .filter(|e| e.oid.to_id_string() == "1.3.6.1.4.1.57264.45832.1");
        let extension = credentials.next()?;
        if credentials.next().is_some() || !(1..=1024).contains(&extension.value.len()) {
            return None;
        }
        let ([], encoded) = parse_der_octetstring(extension.value).ok()? else {
            return None;
        };
        let member: Value = serde_json::from_slice(encoded.as_slice().ok()?).ok()?;
        let key = STANDARD.encode(cert.public_key().raw);
        if member["publicKey"] != key || member["relayBinding"] != group {
            return None;
        }
        phone::verify_credential(&member, AUTHORITY, now).ok()?;
        Some(Self::Mobile {
            key,
            expires: member["expiresUnix"]
                .as_i64()?
                .min(cert.validity().not_after.timestamp()),
        })
    }

    pub fn allows(&self, op: &str) -> bool {
        match self {
            Self::Windows => true,
            Self::Mobile { expires, .. } => {
                *expires > time::OffsetDateTime::now_utc().unix_timestamp()
                    && crate::mobile_identity::allows(op)
            }
        }
    }
}

struct Device(Arc<Identity>);
struct Signature(Arc<Identity>, SignatureScheme);
impl fmt::Debug for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Device")
    }
}
impl fmt::Debug for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.1.fmt(f)
    }
}
impl SigningKey for Device {
    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::RSA
    }
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        let scheme = [
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PKCS1_SHA256,
        ]
        .into_iter()
        .find(|s| offered.contains(s))?;
        Some(Box::new(Signature(self.0.clone(), scheme)))
    }
}
impl Signer for Signature {
    fn scheme(&self) -> SignatureScheme {
        self.1
    }
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, Error> {
        self.0
            .sign_tls_sha256(message, self.1 == SignatureScheme::RSA_PSS_SHA256)
            .map_err(|_| Error::General("Windows certificate signing failed.".into()))
    }
}

#[derive(Debug)]
struct Peer(Option<String>, WebPkiSupportedAlgorithms);
impl ClientCertVerifier for Peer {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn client_auth_mandatory(&self) -> bool {
        true
    }
    fn verify_client_cert(
        &self,
        leaf: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        Controller::from_leaf(leaf.as_ref(), self.0.as_deref())
            .map(|_| ClientCertVerified::assertion())
            .ok_or(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ))
    }
    fn verify_tls12_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        crypto::verify_tls12_signature(msg, cert, sig, &self.1)
    }
    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        crypto::verify_tls13_signature(msg, cert, sig, &self.1)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.1.supported_schemes()
    }
}

pub(crate) fn receiver(identity: Arc<Identity>, group: Option<String>) -> io::Result<TlsAcceptor> {
    let provider = Arc::new(rd_controller::tls_provider());
    let verifier = Arc::new(Peer(group, provider.signature_verification_algorithms));
    let identity = CertifiedKey::new(
        vec![CertificateDer::from(identity.certificate_der()?)],
        Arc::new(Device(identity)),
    );
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_client_cert_verifier(verifier)
        .with_cert_resolver(Arc::new(SingleCertAndKey::from(identity)));
    config.send_tls13_tickets = 0;
    config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    Ok(TlsAcceptor::from(Arc::new(config)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unrelated_credentials_are_never_controller_certificates() {
        let bytes = rd_update_job::identity::receiver().unwrap();
        let device = Identity::from_pfx(&bytes).unwrap();
        let cert = device.certificate_der().unwrap();
        assert!(Controller::from_leaf(&cert, None).is_none());
        assert!(Controller::from_leaf(&cert, Some(&"A".repeat(64))).is_none());
        let signed = device
            .sign_tls_sha256(b"local handshake test", true)
            .unwrap();
        let (_, parsed) = X509Certificate::from_der(&cert).unwrap();
        ring::signature::UnparsedPublicKey::new(
            &ring::signature::RSA_PSS_2048_8192_SHA256,
            parsed.public_key().subject_public_key.data.as_ref(),
        )
        .verify(b"local handshake test", &signed)
        .unwrap();
    }
}
