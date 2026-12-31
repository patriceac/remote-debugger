//! First enrollment uses an ephemeral CNG key and memory certificate store.
//! The updater and the receiver have separate identities and lifetimes.
use crate::{checked, require};
use std::{
    io,
    ptr::{null, null_mut},
};
use time::{Duration, OffsetDateTime};
use windows_sys::{
    Win32::{Foundation::SYSTEMTIME, Security::Cryptography::*},
    core::w,
};
use zeroize::Zeroizing;

struct Object(NCRYPT_HANDLE);
impl Drop for Object {
    fn drop(&mut self) {
        unsafe {
            NCryptFreeObject(self.0);
        }
    }
}

struct Certificate(*mut CERT_CONTEXT);
impl Drop for Certificate {
    fn drop(&mut self) {
        unsafe {
            CertFreeCertificateContext(self.0);
        }
    }
}

struct Store(HCERTSTORE);
impl Drop for Store {
    fn drop(&mut self) {
        unsafe {
            CertCloseStore(self.0, 0);
        }
    }
}

fn status(result: i32) -> io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result))
    }
}

fn utc(t: OffsetDateTime) -> SYSTEMTIME {
    SYSTEMTIME {
        wYear: t.year() as u16,
        wMonth: t.month() as u16,
        wDay: t.day() as u16,
        wHour: t.hour() as u16,
        wMinute: t.minute() as u16,
        wSecond: t.second() as u16,
        ..Default::default()
    }
}

pub fn generate() -> io::Result<Zeroizing<Vec<u8>>> {
    generate_pfx(false)
}

pub fn receiver() -> io::Result<Zeroizing<Vec<u8>>> {
    generate_pfx(true)
}

fn generate_pfx(receiver: bool) -> io::Result<Zeroizing<Vec<u8>>> {
    // Null key name selects a memory-only CNG key. Ownership transfers to
    // the certificate only after the association succeeds.
    unsafe {
        let mut provider = 0;
        status(NCryptOpenStorageProvider(
            &mut provider,
            MS_KEY_STORAGE_PROVIDER,
            0,
        ))?;
        let provider = Object(provider);
        let mut key = 0;
        status(NCryptCreatePersistedKey(
            provider.0,
            &mut key,
            NCRYPT_RSA_ALGORITHM,
            null(),
            0,
            NCRYPT_SILENT_FLAG,
        ))?;
        let key = Object(key);
        for (name, value) in [
            (
                NCRYPT_LENGTH_PROPERTY,
                if receiver { 3072u32 } else { 2048u32 },
            ),
            (
                NCRYPT_EXPORT_POLICY_PROPERTY,
                NCRYPT_ALLOW_EXPORT_FLAG | NCRYPT_ALLOW_PLAINTEXT_EXPORT_FLAG,
            ),
        ] {
            status(NCryptSetProperty(
                key.0,
                name,
                value.to_le_bytes().as_ptr(),
                4,
                NCRYPT_SILENT_FLAG,
            ))?;
        }
        status(NCryptFinalizeKey(key.0, NCRYPT_SILENT_FLAG))?;

        let mut name = [0u8; 256];
        let mut length = name.len() as u32;
        checked(CertStrToNameW(
            X509_ASN_ENCODING,
            if receiver {
                w!("CN=RemoteDebugger")
            } else {
                w!("CN=Remote Debugger Updater")
            },
            CERT_X500_NAME_STR,
            null(),
            name.as_mut_ptr(),
            &mut length,
            null_mut(),
        ))?;
        let subject = CRYPT_INTEGER_BLOB {
            pbData: name.as_mut_ptr(),
            cbData: length,
        };
        let algorithm = CRYPT_ALGORITHM_IDENTIFIER {
            pszObjId: szOID_RSA_SHA256RSA.cast_mut(),
            ..Default::default()
        };
        let now = OffsetDateTime::now_utc();
        let start = utc(now
            - if receiver {
                Duration::days(1)
            } else {
                Duration::minutes(5)
            });
        let year = now.year() + if receiver { 5 } else { 10 };
        let end = utc(now
            .replace_year(year)
            .or_else(|_| (now - Duration::days(1)).replace_year(year))
            .map_err(io::Error::other)?);
        let context = CertCreateSelfSignCertificate(
            key.0,
            &subject,
            CERT_CREATE_SELFSIGN_NO_KEY_INFO,
            null(),
            &algorithm,
            &start,
            &end,
            null(),
        );
        if context.is_null() {
            return Err(io::Error::last_os_error());
        }
        let cert = Certificate(context);
        let raw = CertOpenStore(
            CERT_STORE_PROV_MEMORY,
            0,
            0,
            CERT_STORE_CREATE_NEW_FLAG,
            null(),
        );
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let store = Store(raw);
        let binding = CERT_KEY_CONTEXT {
            cbSize: size_of::<CERT_KEY_CONTEXT>() as u32,
            Anonymous: CERT_KEY_CONTEXT_0 { hNCryptKey: key.0 },
            dwKeySpec: CERT_NCRYPT_KEY_SPEC,
        };
        checked(CertSetCertificateContextProperty(
            cert.0,
            CERT_KEY_CONTEXT_PROP_ID,
            CERT_SET_PROPERTY_INHIBIT_PERSIST_FLAG,
            (&raw const binding).cast(),
        ))?;
        std::mem::forget(key);
        checked(CertAddCertificateLinkToStore(
            store.0,
            cert.0,
            CERT_STORE_ADD_ALWAYS,
            null_mut(),
        ))?;
        let flags = EXPORT_PRIVATE_KEYS | REPORT_NOT_ABLE_TO_EXPORT_PRIVATE_KEY;
        let mut blob = CRYPT_INTEGER_BLOB::default();
        checked(PFXExportCertStoreEx(
            store.0,
            &mut blob,
            null(),
            null(),
            flags,
        ))?;
        require((1..=1024 * 1024).contains(&blob.cbData))?;
        let mut pfx = Zeroizing::new(vec![0u8; blob.cbData as usize]);
        blob.pbData = pfx.as_mut_ptr();
        checked(PFXExportCertStoreEx(
            store.0,
            &mut blob,
            null(),
            null(),
            flags,
        ))?;
        pfx.truncate(blob.cbData as usize);
        Ok(pfx)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn in_memory_identity_round_trips_into_the_resident_service() {
        let pfx = super::generate().unwrap();
        let a = rd_device_proof::Identity::from_pfx(&pfx).unwrap();
        let b = rd_device_proof::Identity::from_pfx(&pfx).unwrap();
        assert_eq!(a.fingerprint(), b.fingerprint());
        assert_eq!(a.headers("GET", "/test", &[], None).unwrap().len(), 4);
    }
}
