//! Device-authenticated requests to the existing Windows update origin. Routes
//! and response limits are fixed here. No server reply supplies a download URL.
use crate::{
    Stop, checked, require,
    storage::{self, Release},
    wide,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rd_device_proof::Identity;
use rd_update_job::{Publisher, verify_package, version};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    ffi::c_void,
    fmt,
    io::{self, Write},
    path::Path,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::{Win32::Networking::WinHttp::*, core::w};

const CHUNK: usize = 16 * 1024 * 1024;
const MAX_MANIFEST: usize = 4096;
const MAX_REQUEST: usize = 8192;

#[derive(Debug, Deserialize)]
pub struct Manifest {
    product: String,
    #[serde(flatten)]
    pub release: Release,
    size: usize,
    signature: String,
}

pub fn release_number(s: &str) -> bool {
    version(s).is_ok_and(|v| s == format!("{}.{}.{}", v[0], v[1], v[2]))
}

impl Manifest {
    fn parse(raw: &[u8], publisher: &Publisher) -> io::Result<Self> {
        require(raw.len() <= MAX_MANIFEST)?;
        let manifest: Self = storage::decode(raw)?;
        manifest.release.validate()?;
        let item = &manifest.release;
        require(
            manifest.product == "RemoteDebugger.Windows.v1"
                && release_number(&item.version)
                && (1..=32 * CHUNK).contains(&manifest.size)
                && (1..=1024).contains(&manifest.signature.len()),
        )?;
        let message = format!(
            "{}|{}|{}|{}",
            manifest.product, item.version, item.sha256, manifest.size
        );
        let sig = STANDARD
            .decode(&manifest.signature)
            .map_err(|_| io::ErrorKind::InvalidData)?;
        publisher.verify_manifest(message.as_bytes(), &sig)?;
        Ok(manifest)
    }
}

struct Handle(*mut c_void);
impl Handle {
    fn open(raw: *mut c_void) -> io::Result<Self> {
        if raw.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(raw))
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}

#[derive(Debug)]
pub struct HttpFailure {
    pub code: Option<u32>,
    cause: Option<io::Error>,
}
impl fmt::Display for HttpFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Signed Windows feed request failed")
    }
}
impl std::error::Error for HttpFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cause.as_ref().map(|e| e as &dyn std::error::Error)
    }
}

pub fn http_error(e: &io::Error) -> Option<&HttpFailure> {
    e.get_ref()?.downcast_ref::<HttpFailure>()
}

fn wrap(e: io::Error) -> io::Error {
    if e.kind() == io::ErrorKind::Interrupted || http_error(&e).is_some() {
        e
    } else {
        io::Error::other(HttpFailure {
            code: None,
            cause: Some(e),
        })
    }
}

pub struct Feed<'a> {
    connection: Handle,
    _session: Handle,
    pub identity: &'a Identity,
    pub publisher: &'a Publisher,
    pub stop: &'a Stop,
}

impl<'a> Feed<'a> {
    pub fn open(
        identity: &'a Identity,
        publisher: &'a Publisher,
        stop: &'a Stop,
    ) -> io::Result<Self> {
        stop.check()?;
        unsafe {
            let session = Handle::open(WinHttpOpen(
                w!("RemoteDebuggerUpdater"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                null(),
                null(),
                0,
            ))
            .map_err(wrap)?;
            checked(WinHttpSetTimeouts(session.0, 10000, 10000, 15000, 15000)).map_err(wrap)?;
            let connection = Handle::open(WinHttpConnect(
                session.0,
                w!("remote-debugger-relay.pmelekian.workers.dev"),
                443,
                0,
            ))
            .map_err(wrap)?;
            Ok(Self {
                connection,
                _session: session,
                identity,
                publisher,
                stop,
            })
        }
    }

    fn send(&self, route: &str, body: Option<&[u8]>, limit: usize) -> io::Result<Vec<u8>> {
        let path = format!("/v1/windows/{route}");
        let (verb, expected) = if body.is_some() {
            ("POST", 204u32)
        } else {
            ("GET", 200u32)
        };
        let bytes = body.unwrap_or_default();
        require(bytes.len() <= MAX_REQUEST && limit <= CHUNK)?;
        let mut headers = String::new();
        for (name, value) in self.identity.headers(verb, &path, bytes, None)? {
            headers.push_str(&format!("{name}: {value}\r\n"));
        }
        if body.is_some() {
            headers.push_str("Content-Type: application/json\r\n");
        }
        self.stop.check()?;
        let start = Instant::now();
        // Keep normal Windows TLS validation and never forward device proofs
        // or the service account's credentials through redirects/challenges.
        unsafe {
            let req = Handle::open(WinHttpOpenRequest(
                self.connection.0,
                wide(verb).as_ptr(),
                wide(path).as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ))?;
            let disabled = WINHTTP_DISABLE_AUTHENTICATION
                | WINHTTP_DISABLE_COOKIES
                | WINHTTP_DISABLE_REDIRECTS;
            checked(WinHttpSetOption(
                req.0,
                WINHTTP_OPTION_DISABLE_FEATURE,
                (&raw const disabled).cast(),
                4,
            ))?;
            let len = bytes.len() as u32;
            let payload = if bytes.is_empty() {
                null()
            } else {
                bytes.as_ptr().cast()
            };
            checked(WinHttpSendRequest(
                req.0,
                wide(headers).as_ptr(),
                u32::MAX,
                payload,
                len,
                len,
                0,
            ))?;
            checked(WinHttpReceiveResponse(req.0, null_mut()))?;
            let mut status = 0u32;
            checked(WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&raw mut status).cast(),
                &mut 4,
                null_mut(),
            ))?;
            if status != expected {
                return Err(io::Error::other(HttpFailure {
                    code: Some(status),
                    cause: None,
                }));
            }
            let mut data = vec![0u8; limit + 1];
            let mut used = 0;
            while used < data.len() {
                self.stop.check()?;
                if start.elapsed() >= Duration::from_secs(90) {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                let mut n = 0;
                let dst = &mut data[used..];
                checked(WinHttpReadData(
                    req.0,
                    dst.as_mut_ptr().cast(),
                    dst.len() as u32,
                    &mut n,
                ))?;
                if n == 0 {
                    data.truncate(used);
                    return Ok(data);
                }
                used += n as usize;
            }
            Err(io::ErrorKind::InvalidData.into())
        }
    }

    fn post(&self, path: &str, data: &Value) -> io::Result<()> {
        self.send(path, Some(&serde_json::to_vec(data)?), 0)
            .map(drop)
            .map_err(wrap)
    }
    pub fn check(&self) -> io::Result<Manifest> {
        let raw = self.send("latest.json", None, MAX_MANIFEST).map_err(wrap)?;
        Manifest::parse(&raw, self.publisher)
    }
    pub fn report(&self, state: &str, release: &Release) -> io::Result<()> {
        self.post(
            "report",
            &json!({"state":state,"version":release.version,"sha256":release.sha256,
            "updaterVersion":env!("CARGO_PKG_VERSION")}),
        )
    }
    pub fn presence(&self, account: &str, name: &str) -> io::Result<()> {
        self.post(
            "jobs/presence",
            &json!({"account":account,"accountName":name}),
        )
    }
    pub fn jobs(&self) -> io::Result<Vec<Value>> {
        let raw = self.send("jobs/poll", None, MAX_REQUEST).map_err(wrap)?;
        #[derive(Deserialize)]
        struct Orders {
            jobs: Vec<Value>,
        }
        let orders: Orders = storage::decode(&raw)?;
        require(orders.jobs.len() <= 2)?;
        Ok(orders.jobs)
    }
    pub fn job_report(&self, id: &str, state: &str, detail: &str) -> io::Result<()> {
        self.post(
            "jobs/report",
            &json!({"id":id,"state":state,"detail":detail}),
        )
    }
    pub fn stage(&self, manifest: &Manifest, dest: &Path) -> io::Result<()> {
        let item = &manifest.release;
        let verify = || {
            verify_package(
                dest,
                &item.version,
                &item.sha256,
                self.publisher.fingerprint(),
            )
        };
        if dest.try_exists()? && storage::hash(dest)? == item.sha256 {
            return verify();
        }
        let result = (|| {
            let mut file = storage::create(dest)?;
            for i in 0..manifest.size.div_ceil(CHUNK) {
                let expected = CHUNK.min(manifest.size - i * CHUNK);
                let bytes = self
                    .send(&format!("{}/{i}.bin", item.sha256), None, expected)
                    .map_err(wrap)?;
                require(bytes.len() == expected)?;
                file.write_all(&bytes)?;
            }
            file.sync_all()?;
            drop(file);
            verify()
        })();
        if result.is_err() {
            let _ = storage::remove(dest);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires local signed RD build and the Windows release manifest"]
    fn saved_release_manifest_has_a_valid_signature_and_fails_after_a_change() {
        let path = std::env::var_os("RD_TEST_SIGNED_IMAGE").unwrap();
        let publisher = Publisher::inspect(Path::new(&path)).unwrap();
        let path = std::env::var_os("RD_TEST_MANIFEST").unwrap();
        let bytes = std::fs::read(path).unwrap();
        Manifest::parse(&bytes, &publisher).unwrap();
        for (k, v) in [
            ("product", json!("other")),
            ("version", json!("0.00.1")),
            ("sha256", json!("F".repeat(64))),
            ("size", json!(32 * CHUNK + 1)),
            ("size", json!(1)),
        ] {
            let mut data: Value = serde_json::from_slice(&bytes).unwrap();
            data[k] = v;
            assert!(Manifest::parse(&serde_json::to_vec(&data).unwrap(), &publisher).is_err());
        }
    }
}
