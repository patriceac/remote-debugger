//! Inner, mutually authenticated TLS over either a direct socket or an opaque
//! relay. Each connection has its own verifier and no resumable grant. Windows
//! signs with the existing key container; the key never crosses this boundary.
use rustls::{
    CertificateError, ClientConfig, ClientConnection, Connection, DigitallySignedStruct,
    DistinguishedName, Error, ServerConfig, ServerConnection, SignatureAlgorithm, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{self, WebPkiSupportedAlgorithms},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
    sign::{CertifiedKey, Signer, SigningKey, SingleCertAndKey},
};
use std::{
    io::{self, Read, Write},
    ptr,
    sync::{Arc, Mutex},
};

type Verify = extern "system" fn(*const u8, usize) -> i32;
type Sign = extern "system" fn(u16, *const u8, usize, *mut u8, usize) -> i32;

#[derive(Debug)]
struct Identity(bool, Sign);
#[derive(Debug)]
struct Signature(SignatureScheme, Sign);

impl SigningKey for Identity {
    fn algorithm(&self) -> SignatureAlgorithm {
        if self.0 {
            SignatureAlgorithm::RSA
        } else {
            SignatureAlgorithm::ECDSA
        }
    }

    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        use SignatureScheme::*;
        let schemes: &[SignatureScheme] = if self.0 {
            &[
                RSA_PSS_SHA256,
                RSA_PSS_SHA384,
                RSA_PSS_SHA512,
                RSA_PKCS1_SHA256,
                RSA_PKCS1_SHA384,
                RSA_PKCS1_SHA512,
            ]
        } else {
            &[ECDSA_NISTP256_SHA256]
        };
        let scheme = schemes.iter().find(|s| offered.contains(s))?;
        Some(Box::new(Signature(*scheme, self.1)))
    }
}

impl Signer for Signature {
    fn scheme(&self) -> SignatureScheme {
        self.0
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, Error> {
        let mut signature = vec![0; 1024];
        let n = (self.1)(
            self.0.into(),
            message.as_ptr(),
            message.len(),
            signature.as_mut_ptr(),
            signature.len(),
        );
        if n <= 0 || n as usize > signature.len() {
            return Err(Error::General("Windows certificate signing failed.".into()));
        }
        signature.truncate(n as usize);
        Ok(signature)
    }
}

#[derive(Debug)]
struct Peer(Verify, WebPkiSupportedAlgorithms);

impl Peer {
    fn authorize(&self, leaf: &CertificateDer<'_>) -> Result<(), Error> {
        if (self.0)(leaf.as_ref().as_ptr(), leaf.len()) != 1 {
            return Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(())
    }
}

// The application checks certificate identity and grant scope. rustls still
// verifies possession of the private key in both directions and TLS versions.
macro_rules! verify_signatures {
    () => {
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
    };
}

impl ServerCertVerifier for Peer {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.authorize(leaf)?;
        Ok(ServerCertVerified::assertion())
    }
    verify_signatures!();
}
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
        self.authorize(leaf)?;
        Ok(ClientCertVerified::assertion())
    }
    verify_signatures!();
}

pub struct Tls(Mutex<Connection>);

#[allow(deprecated)]
fn connect(server: bool, der: &[u8], sign: Sign, verify: Verify) -> Result<Connection, Error> {
    let provider = Arc::new(crypto::ring::default_provider());
    let verifier = Arc::new(Peer(verify, provider.signature_verification_algorithms));
    let identity = CertifiedKey::new(
        vec![CertificateDer::from(der.to_vec())],
        Arc::new(Identity(server, sign)),
    );
    let cert = Arc::new(SingleCertAndKey::from(identity));
    if server {
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_client_cert_verifier(verifier)
            .with_cert_resolver(cert);
        config.send_tls13_tickets = 0;
        Ok(ServerConnection::new(Arc::new(config))?.into())
    } else {
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_cert_resolver(cert);
        config.resumption = rustls::client::Resumption::disabled();
        let name = ServerName::try_from("RemoteDebugger")
            .map_err(|_| Error::General("Invalid TLS name.".into()))?;
        Ok(ClientConnection::new(Arc::new(config), name)?.into())
    }
}

/// # Safety
/// DER is borrowed for this call. Both callbacks must live through close.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_tls_open(
    server: i32,
    der: *const u8,
    len: usize,
    sign: Option<Sign>,
    verify: Option<Verify>,
) -> *mut Tls {
    let (Some(sign), Some(verify)) = (sign, verify) else {
        return ptr::null_mut();
    };
    if der.is_null() || !(1..=1024 * 1024).contains(&len) {
        return ptr::null_mut();
    }
    let cert = unsafe { std::slice::from_raw_parts(der, len) };
    match connect(server != 0, cert, sign, verify) {
        Ok(tls) => Box::into_raw(Box::new(Tls(Mutex::new(tls)))),
        Err(_) => ptr::null_mut(),
    }
}

/// # Safety
/// The handle stays alive for the call. Input buffers for feed and write are
/// readable, drain and read require writable buffers. No blocking IO under lock.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_tls_step(
    handle: *const Tls,
    op: i32,
    data: *mut u8,
    len: i32,
) -> i32 {
    let Some(tls) = (unsafe { handle.as_ref() }) else {
        return -1;
    };
    let Ok(mut tls) = tls.0.lock() else { return -1 };
    if op == 0 {
        return i32::from(tls.is_handshaking()) | (i32::from(tls.wants_write()) << 1);
    }
    if data.is_null() || len <= 0 {
        return -1;
    }
    let input = || unsafe { std::slice::from_raw_parts(data, len as usize) };
    let output = || unsafe { std::slice::from_raw_parts_mut(data, len as usize) };
    let result = match op {
        1 => {
            let Ok(n) = tls.read_tls(&mut input()) else {
                return -1;
            };
            return if tls.process_new_packets().is_ok() {
                n as i32
            } else {
                -1
            };
        }
        2 => tls.write_tls(&mut output()),
        3 => tls.reader().read(output()),
        4 => tls.writer().write(input()),
        _ => return -1,
    };
    match result {
        Ok(n) => n as i32,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => -2,
        Err(_) => -1,
    }
}

/// # Safety
/// Called exactly once after the last operation on the handle.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_tls_close(handle: *mut Tls) {
    if !handle.is_null() {
        unsafe { drop(Box::from_raw(handle)) }
    }
}
