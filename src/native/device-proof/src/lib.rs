//! Device proofs shared by the Windows receiver and independent updater.
//! Keep the signed bytes identical to WindowsFeed.Headers.

use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::{
    io,
    ptr::{null, null_mut},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::Security::Cryptography::*;
use zeroize::Zeroizing;

/// Public verification key shared by receiver discovery, maintenance, enrollment and the catalog.
pub const AUTHORITY: &str = "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEsl7SJeEx4X++vk1jndocVn8NaUgENs8ubXHassqM3Ji9aibaf7etWfDRuvZpWs/JaJ2D33Q8R/omWooWhxR8HA==";

pub struct Identity {
    certificate: String,
    fingerprint: String,
    key: Mutex<Key>,
}

struct Key {
    store: HCERTSTORE,
    context: *mut CERT_CONTEXT,
    handle: NCRYPT_KEY_HANDLE,
}

// This in-memory cert store and its CNG key are process handles. Only one
// thread can use the key at a time, and the cert outlives borrowed handles.
unsafe impl Send for Key {}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            if !self.context.is_null() {
                CertFreeCertificateContext(self.context);
            }
            CertCloseStore(self.store, 0);
        }
    }
}

impl Identity {
    /// Import the application's single self-signed certificate without creating
    /// a persistent key container. The caller still owns its original PFX.
    pub fn from_pfx(bytes: &[u8]) -> io::Result<Self> {
        if bytes.is_empty() || bytes.len() > 1024 * 1024 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut pfx = Zeroizing::new(bytes.to_vec());
        let blob = CRYPT_INTEGER_BLOB {
            cbData: pfx.len() as u32,
            pbData: pfx.as_mut_ptr(),
        };
        // PFXImportCertStore consumes the buffer synchronously. All handles
        // are released by Key on both success and failure.
        unsafe {
            let store =
                PFXImportCertStore(&blob, null(), PKCS12_NO_PERSIST_KEY | PKCS12_ALWAYS_CNG_KSP);
            if store.is_null() {
                return Err(io::Error::last_os_error());
            }
            let context = CertEnumCertificatesInStore(store, null());
            let mut key = Key {
                store,
                context,
                handle: 0,
            };
            if context.is_null() {
                return Err(io::Error::last_os_error());
            }
            // PKCS12_NO_PERSIST_KEY attaches a borrowed key to the cert,
            // without provider info for a persistent key lookup.
            let mut binding = CERT_KEY_CONTEXT::default();
            let mut size = size_of::<CERT_KEY_CONTEXT>() as u32;
            if CertGetCertificateContextProperty(
                context,
                CERT_KEY_CONTEXT_PROP_ID,
                (&raw mut binding).cast(),
                &mut size,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            if size != size_of::<CERT_KEY_CONTEXT>() as u32
                || binding.dwKeySpec != CERT_NCRYPT_KEY_SPEC
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            key.handle = binding.Anonymous.hNCryptKey;
            if key.handle == 0 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let cert = &*context;
            let der = std::slice::from_raw_parts(cert.pbCertEncoded, cert.cbCertEncoded as usize);
            Ok(Self {
                certificate: STANDARD.encode(der),
                fingerprint: format!("{:X}", Sha256::digest(der)),
                key: Mutex::new(key),
            })
        }
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn certificate_der(&self) -> io::Result<Vec<u8>> {
        STANDARD
            .decode(&self.certificate)
            .map_err(|_| io::ErrorKind::InvalidData.into())
    }

    /// rustls supplies the handshake transcript and chooses an offered RSA
    /// signature scheme. The same non-persistent CNG key signs the device proofs.
    pub fn sign_tls_sha256(&self, message: &[u8], pss: bool) -> io::Result<Vec<u8>> {
        self.sign_hash(&Sha256::digest(message).into(), pss)
    }

    pub fn headers(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
        session_key: Option<&str>,
    ) -> io::Result<[(&'static str, String); 4]> {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs()
            .to_string();
        let mut random = [0u8; 32];
        let status = unsafe {
            BCryptGenRandom(
                null_mut(),
                random.as_mut_ptr(),
                random.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status));
        }
        let nonce: String = random.iter().map(|b| format!("{b:02X}")).collect();
        let message = format!(
            "RD.Device.1\n{method}\n{path}\n{:X}\n{time}\n{nonce}\n",
            Sha256::digest(body),
        );
        let digest = Sha256::new()
            .chain_update(message)
            .chain_update(session_key.unwrap_or_default())
            .finalize();
        let signature = self.sign_hash(&digest.into(), false)?;
        Ok([
            ("X-Device-Certificate", self.certificate.clone()),
            ("X-Device-Time", time),
            ("X-Device-Nonce", nonce),
            ("X-Device-Signature", STANDARD.encode(signature)),
        ])
    }

    fn sign_hash(&self, digest: &[u8; 32], pss: bool) -> io::Result<Vec<u8>> {
        let pkcs1 = BCRYPT_PKCS1_PADDING_INFO {
            pszAlgId: BCRYPT_SHA256_ALGORITHM,
        };
        let pss_padding = BCRYPT_PSS_PADDING_INFO {
            pszAlgId: BCRYPT_SHA256_ALGORITHM,
            cbSalt: digest.len() as u32,
        };
        let (padding, flags) = if pss {
            ((&raw const pss_padding).cast(), NCRYPT_PAD_PSS_FLAG)
        } else {
            ((&raw const pkcs1).cast(), NCRYPT_PAD_PKCS1_FLAG)
        };
        let mut signature = [0u8; 1024];
        let mut written = 0;
        let key = self.key.lock().map_err(|_| io::ErrorKind::Other)?;
        // The application issues 2048- and 3072-bit RSA identities. CNG
        // fails closed for unsupported keys and insufficient output space.
        let status = unsafe {
            NCryptSignHash(
                key.handle,
                padding,
                digest.as_ptr(),
                digest.len() as u32,
                signature.as_mut_ptr(),
                signature.len() as u32,
                &mut written,
                flags | NCRYPT_SILENT_FLAG,
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status));
        }
        Ok(signature[..written as usize].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn dotnet_verifies_native_proof_for_an_ephemeral_identity() {
        let run = |script: &str| {
            let output = Command::new("pwsh")
                .args(["-NoProfile", "-NonInteractive", "-Command", script])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        };
        let pfx = Zeroizing::new(run(r#"
            using namespace System.Security.Cryptography
            using namespace System.Security.Cryptography.X509Certificates
            $ErrorActionPreference = 'Stop'
            $key = [RSA]::Create(2048)
            $request = [CertificateRequest]::new('CN=RD test',$key,[HashAlgorithmName]::SHA256,[RSASignaturePadding]::Pkcs1)
            $cert = $request.CreateSelfSigned([DateTimeOffset]::UtcNow.AddMinutes(-1), [DateTimeOffset]::UtcNow.AddHours(1))
            [Console]::OpenStandardOutput().Write($cert.Export([X509ContentType]::Pfx))
        "#));
        let identity = Identity::from_pfx(&pfx).unwrap();
        let [(_, cert), (_, time), (_, nonce), (_, signature)] = identity
            .headers("POST", "/test", b"{}", Some("session"))
            .unwrap();
        assert_eq!(
            identity.fingerprint(),
            format!("{:X}", Sha256::digest(STANDARD.decode(&cert).unwrap()))
        );
        assert_eq!(nonce.len(), 64);
        assert_ne!(
            identity.headers("POST", "/test", b"{}", None).unwrap()[2].1,
            nonce
        );
        run(&format!(
            r#"
            using namespace System.Security.Cryptography
            using namespace System.Security.Cryptography.X509Certificates
            $ErrorActionPreference = 'Stop'
            $cert = [X509Certificate2]::new([Convert]::FromBase64String('{cert}'))
            $rsa = [RSACertificateExtensions]::GetRSAPublicKey($cert)
            $body = [Text.Encoding]::UTF8.GetBytes('{{}}')
            $hash = [Convert]::ToHexString([SHA256]::HashData($body))
            $msg = 'RD.Device.1','POST','/test',$hash,'{time}','{nonce}','session' -join [char]10
            if (!$rsa.VerifyData([Text.Encoding]::UTF8.GetBytes($msg),[Convert]::FromBase64String('{signature}'),[HashAlgorithmName]::SHA256,[RSASignaturePadding]::Pkcs1)) {{exit 1}}
        "#
        ));
    }
}
