//! Windows policy evaluation and an independent check of both the embedded CMS
//! signature and its SHA-256 PE digest. No publisher is added to a trust store.
use super::{checked, pin_file, require, wide};
use sha2::{Digest, Sha256};
use std::{
    ffi::{CStr, c_void},
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
    ptr::{null, null_mut},
    slice,
};
use subtle::ConstantTimeEq;
use windows_sys::Win32::{
    Foundation::{CERT_E_UNTRUSTEDROOT, LocalFree},
    Security::{Cryptography::*, WinTrust::*},
};

/// A publisher obtained from a validated image or a pinned DER certificate.
pub struct Publisher {
    fingerprint: String,
    key: BCRYPT_KEY_HANDLE,
}

impl Drop for Publisher {
    fn drop(&mut self) {
        unsafe {
            BCryptDestroyKey(self.key);
        }
    }
}

impl Publisher {
    /// Use a protected, already trusted installation path to establish publisher identity.
    /// No system trust is granted to the publisher by this operation.
    pub fn inspect(path: &Path) -> io::Result<Self> {
        let mut file = pin_file(path)?;
        let signed = SignedImage::read(&mut file)?;
        Self::with_signer(path, |_, _, cert, fingerprint| {
            check_leaf(cert)?;
            signed.verify(cert)?;
            Self::import(cert, fingerprint)
        })
    }

    /// Catalog entries pin the leaf selected by Windows, including SIP-backed
    /// MSI and MSIX packages. Only a PE can use the self-signed fallback.
    pub fn catalog_signer(path: &Path) -> io::Result<(String, String)> {
        let mut file = pin_file(path)?;
        Self::with_signer(path, |status, context, cert, fingerprint| {
            if status != 0 {
                require(
                    path.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")),
                )?;
                check_leaf(cert)?;
                SignedImage::read(&mut file)?.verify(cert)?;
            }
            let mut display = [0u16; 1024];
            let len = unsafe {
                CertGetNameStringW(
                    context,
                    CERT_NAME_SIMPLE_DISPLAY_TYPE,
                    0,
                    null(),
                    display.as_mut_ptr(),
                    display.len() as u32,
                )
            } as usize;
            require(len > 1 && len < display.len())?;
            let name =
                String::from_utf16(&display[..len - 1]).map_err(|_| io::ErrorKind::InvalidData)?;
            Ok((name.trim().to_owned(), fingerprint))
        })
    }

    fn with_signer<T>(
        path: &Path,
        read: impl FnOnce(i32, &CERT_CONTEXT, &CERT_INFO, String) -> io::Result<T>,
    ) -> io::Result<T> {
        let name = wide(std::path::absolute(path)?);
        let mut info = WINTRUST_FILE_INFO {
            cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: name.as_ptr(),
            ..Default::default()
        };
        let mut state = WINTRUST_DATA {
            cbStruct: size_of::<WINTRUST_DATA>() as u32,
            dwUIChoice: WTD_UI_NONE,
            dwUnionChoice: WTD_CHOICE_FILE,
            Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
            dwStateAction: WTD_STATEACTION_VERIFY,
            dwProvFlags: WTD_REVOCATION_CHECK_NONE | WTD_CACHE_ONLY_URL_RETRIEVAL,
            ..Default::default()
        };
        let mut policy = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        // The provider-owned chain and leaf live until WTD_STATEACTION_CLOSE.
        // Consume them before closing that state on every path.
        unsafe {
            let code = WinVerifyTrust(null_mut(), &mut policy, (&raw mut state).cast());
            let result = (|| {
                if code != 0 && code != CERT_E_UNTRUSTEDROOT {
                    return Err(io::Error::from_raw_os_error(code));
                }
                require(!state.hWVTStateData.is_null())?;
                let data = WTHelperProvDataFromStateData(state.hWVTStateData);
                require(!data.is_null())?;
                let signer = WTHelperGetProvSignerFromChain(data, 0, 0, 0);
                require(!signer.is_null())?;
                let leaf = WTHelperGetProvCertFromChain(signer, 0);
                require(!leaf.is_null() && !(*leaf).pCert.is_null())?;
                let context = &*(*leaf).pCert;
                let cert = context
                    .pCertInfo
                    .as_ref()
                    .ok_or(io::ErrorKind::InvalidData)?;
                require(!context.pbCertEncoded.is_null() && context.cbCertEncoded > 0)?;
                let der =
                    slice::from_raw_parts(context.pbCertEncoded, context.cbCertEncoded as usize);
                read(code, context, cert, format!("{:X}", Sha256::digest(der)))
            })();
            state.dwStateAction = WTD_STATEACTION_CLOSE;
            WinVerifyTrust(null_mut(), &mut policy, (&raw mut state).cast());
            result
        }
    }

    fn import(cert: &CERT_INFO, fingerprint: String) -> io::Result<Self> {
        let mut key = null_mut();
        unsafe {
            checked(CryptImportPublicKeyInfoEx2(
                X509_ASN_ENCODING,
                &cert.SubjectPublicKeyInfo,
                0,
                null(),
                &mut key,
            ))?;
        }
        Ok(Self { fingerprint, key })
    }

    pub(crate) fn from_pinned_der(der: &[u8], pin: &str) -> io::Result<Self> {
        let fingerprint = format!("{:X}", Sha256::digest(der));
        require(fingerprint == pin)?;
        // The imported key is independent of the temporary certificate context.
        unsafe {
            let context =
                CertCreateCertificateContext(X509_ASN_ENCODING, der.as_ptr(), der.len() as u32);
            require(!context.is_null())?;
            let result = (*context)
                .pCertInfo
                .as_ref()
                .ok_or_else(|| io::ErrorKind::InvalidData.into())
                .and_then(|cert| Self::import(cert, fingerprint));
            CertFreeCertificateContext(context);
            result
        }
    }

    /// The uppercase SHA-256 of the signer certificate in DER form.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Verify a Windows release manifest using this publisher's RSA public key.
    pub fn verify_manifest(&self, message: &[u8], signature: &[u8]) -> io::Result<()> {
        require(!signature.is_empty() && signature.len() <= 1024)?;
        let digest = Sha256::digest(message);
        let padding = BCRYPT_PKCS1_PADDING_INFO {
            pszAlgId: BCRYPT_SHA256_ALGORITHM,
        };
        let result = unsafe {
            BCryptVerifySignature(
                self.key,
                (&raw const padding).cast(),
                digest.as_ptr(),
                32,
                signature.as_ptr(),
                signature.len() as u32,
                BCRYPT_PAD_PKCS1,
            )
        };
        require(result == 0)
    }
}

struct Decoded(*mut c_void);
impl Drop for Decoded {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}

impl Decoded {
    // All callers select a fixed Windows structure identifier and matching type.
    fn parse(kind: *const u8, value: &CRYPT_INTEGER_BLOB) -> io::Result<Self> {
        let mut ptr: *mut c_void = null_mut();
        let mut size = 0;
        unsafe {
            checked(CryptDecodeObjectEx(
                X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
                kind,
                value.pbData,
                value.cbData,
                CRYPT_DECODE_ALLOC_FLAG,
                null(),
                (&raw mut ptr).cast(),
                &mut size,
            ))?;
            require(!ptr.is_null())?;
            Ok(Self(ptr))
        }
    }
}

fn check_leaf(cert: &CERT_INFO) -> io::Result<()> {
    // Both extensions are addressed by their actual OIDs. A certificate with
    // unrestricted usage but no explicit code-signing extension is ineligible.
    unsafe {
        require(CertVerifyTimeValidity(null(), cert) == 0)?;
        let find = |oid| CertFindExtension(oid, cert.cExtension, cert.rgExtension).as_ref();
        let eku = find(szOID_ENHANCED_KEY_USAGE).ok_or(io::ErrorKind::InvalidData)?;
        let parsed = Decoded::parse(X509_ENHANCED_KEY_USAGE, &eku.Value)?;
        let usage = &*parsed.0.cast::<CTL_USAGE>();
        require(usage.cUsageIdentifier > 0 && !usage.rgpszUsageIdentifier.is_null())?;
        let ids =
            slice::from_raw_parts(usage.rgpszUsageIdentifier, usage.cUsageIdentifier as usize);
        require(ids.iter().any(|id| {
            !id.is_null()
                && CStr::from_ptr((*id).cast()) == CStr::from_ptr(szOID_PKIX_KP_CODE_SIGNING.cast())
        }))?;
        if let Some(constraint) = find(szOID_BASIC_CONSTRAINTS2) {
            let decoded = Decoded::parse(X509_BASIC_CONSTRAINTS2, &constraint.Value)?;
            require((*decoded.0.cast::<CERT_BASIC_CONSTRAINTS2_INFO>()).fCA == 0)?;
        }
    }
    Ok(())
}

struct SignedImage {
    cms: Vec<u8>,
    digest: [u8; 32],
}

fn chunk<const N: usize>(file: &mut File, offset: u64) -> io::Result<[u8; N]> {
    file.seek(SeekFrom::Start(offset))?;
    let mut buffer = [0; N];
    file.read_exact(&mut buffer)?;
    Ok(buffer)
}

impl SignedImage {
    fn read(file: &mut File) -> io::Result<Self> {
        let size = file.metadata()?.len();
        require((256..=1024 * 1024 * 1024).contains(&size))?;
        let dos = chunk::<64>(file, 0)?;
        require(&dos[..2] == b"MZ")?;
        let pe = u32::from_le_bytes(dos[60..64].try_into().unwrap()) as u64;
        require(pe >= 64 && pe + 256 <= size)?;
        let header = chunk::<256>(file, pe)?;
        require(&header[..4] == b"PE\0\0")?;
        let word = |i: usize| u16::from_le_bytes(header[i..i + 2].try_into().unwrap());
        let dword = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().unwrap()) as u64;
        let end = pe + 24 + word(20) as u64;
        let directory =
            24 + match word(24) {
                0x10b => 96,
                0x20b => 112,
                _ => return Err(io::ErrorKind::InvalidData.into()),
            } + 4 * 8;
        let entry = pe + directory as u64;
        require(entry + 8 <= end && end <= size)?;
        let first = dword(directory);
        let last = first + dword(directory + 4);
        require(first >= end && first + 8 <= last && last <= size)?;
        let mut current = first;
        let cms = loop {
            require(current + 8 <= last)?;
            let info = chunk::<8>(file, current)?;
            let len = u32::from_le_bytes(info[..4].try_into().unwrap()) as u64;
            require(len >= 8 && current + len <= last)?;
            if info[4..] == [0, 2, 2, 0] {
                // A code-signing envelope has no executable payload. Bound
                // allocation independently of the size of the PE being verified.
                require(len <= 16 * 1024 * 1024)?;
                let mut bytes = vec![0; len as usize - 8];
                file.read_exact(&mut bytes)?;
                break bytes;
            }
            current += (len + 7) & !7;
        };
        let checksum = pe + 24 + 64;
        let mut hasher = Sha256::new();
        for (start, stop) in [
            (0, checksum),
            (checksum + 4, entry),
            (entry + 8, first),
            (last, size),
        ] {
            file.seek(SeekFrom::Start(start))?;
            let n = io::copy(&mut file.take(stop - start), &mut hasher)?;
            require(n == stop - start)?;
        }
        Ok(Self {
            cms,
            digest: hasher.finalize().into(),
        })
    }

    fn verify(&self, cert: &CERT_INFO) -> io::Result<()> {
        // Decode the embedded record itself and verify it with the leaf
        // WinVerifyTrust actually selected, including for a private publisher.
        unsafe {
            let msg = CryptMsgOpenToDecode(
                X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
                0,
                0,
                0,
                null(),
                null(),
            );
            if msg.is_null() {
                return Err(io::Error::last_os_error());
            }
            let verified = (|| {
                checked(CryptMsgUpdate(
                    msg,
                    self.cms.as_ptr(),
                    self.cms.len() as u32,
                    1,
                ))?;
                let mut count = 0u32;
                checked(CryptMsgGetParam(
                    msg,
                    CMSG_SIGNER_COUNT_PARAM,
                    0,
                    (&raw mut count).cast(),
                    &mut 4,
                ))?;
                require(count == 1)?;
                checked(CryptMsgControl(
                    msg,
                    0,
                    CMSG_CTRL_VERIFY_SIGNATURE,
                    (cert as *const CERT_INFO).cast(),
                ))?;
                let mut n = 0;
                checked(CryptMsgGetParam(
                    msg,
                    CMSG_CONTENT_PARAM,
                    0,
                    null_mut(),
                    &mut n,
                ))?;
                require(n > 0 && n <= self.cms.len() as u32)?;
                let mut content = vec![0u8; n as usize];
                checked(CryptMsgGetParam(
                    msg,
                    CMSG_CONTENT_PARAM,
                    0,
                    content.as_mut_ptr().cast(),
                    &mut n,
                ))?;
                let raw = CRYPT_INTEGER_BLOB {
                    pbData: content.as_mut_ptr(),
                    cbData: n,
                };
                let decoded = Decoded::parse(SPC_INDIRECT_DATA_CONTENT_STRUCT, &raw)?;
                let spc = &*decoded.0.cast::<SPC_INDIRECT_DATA_CONTENT>();
                require(
                    !spc.DigestAlgorithm.pszObjId.is_null()
                        && CStr::from_ptr(spc.DigestAlgorithm.pszObjId.cast())
                            == CStr::from_ptr(szOID_NIST_sha256.cast()),
                )?;
                require(spc.Digest.cbData == 32 && !spc.Digest.pbData.is_null())?;
                require(bool::from(
                    self.digest
                        .ct_eq(slice::from_raw_parts(spc.Digest.pbData, 32)),
                ))
            })();
            CryptMsgClose(msg);
            verified
        }
    }
}
