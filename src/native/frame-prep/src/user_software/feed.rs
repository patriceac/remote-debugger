//! Downloads for a verified software order. The relay never chooses the host,
//! request path, or a redirect destination for the order signature.
use rd_update_job::MaintenanceOrder;
use std::{
    ffi::c_void,
    io,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::{Win32::Networking::WinHttp::*, core::w};

struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void) -> io::Result<Self> {
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(raw))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn checked(ok: i32) -> io::Result<()> {
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) struct Feed<'a> {
    connection: Handle,
    _session: Handle,
    order: &'a MaintenanceOrder,
}

impl<'a> Feed<'a> {
    pub(super) fn open(order: &'a MaintenanceOrder) -> io::Result<Self> {
        // The worker has already verified the signed ID and base64 signature.
        unsafe {
            let session = Handle::new(WinHttpOpen(
                w!("RemoteDebuggerUserSoftware"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                null(),
                null(),
                0,
            ))?;
            checked(WinHttpSetTimeouts(session.0, 10000, 10000, 15000, 15000))?;
            let connection = Handle::new(WinHttpConnect(
                session.0,
                w!("remote-debugger-relay.pmelekian.workers.dev"),
                443,
                0,
            ))?;
            Ok(Self {
                connection,
                _session: session,
                order,
            })
        }
    }

    pub(super) fn manifest(&self) -> io::Result<Vec<u8>> {
        self.get("manifest.json", 16384)
    }

    pub(super) fn chunk(&self, index: usize, expected: usize) -> io::Result<Vec<u8>> {
        if !(1..=16 * 1024 * 1024).contains(&expected) || index >= 512 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let data = self.get(&format!("{index}.bin"), expected)?;
        if data.len() != expected {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(data)
    }

    fn get(&self, file: &str, limit: usize) -> io::Result<Vec<u8>> {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
        let path = wide(&format!(
            "/v1/windows/jobs/package/{}/{file}",
            self.order.id
        ));
        let header = wide(&format!("X-Software-Order: {}\r\n", self.order.signature));
        let deadline = Instant::now() + Duration::from_secs(90);
        // Synchronous WinHTTP consumes these buffers before returning.
        unsafe {
            let req = Handle::new(WinHttpOpenRequest(
                self.connection.0,
                w!("GET"),
                path.as_ptr(),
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
            checked(WinHttpSendRequest(
                req.0,
                header.as_ptr(),
                u32::MAX,
                null(),
                0,
                0,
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
            if status != 200 {
                return Err(io::Error::other("Software order unavailable"));
            }
            // Probe one byte beyond the limit even when Content-Length is absent.
            let mut response = vec![0u8; limit + 1];
            let mut used = 0;
            while used <= limit {
                let remaining = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis();
                if remaining == 0 {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                if remaining < 15000 {
                    checked(WinHttpSetTimeouts(
                        req.0,
                        10000,
                        10000,
                        15000,
                        remaining as i32,
                    ))?;
                }
                let tail = &mut response[used..];
                let mut n = 0;
                checked(WinHttpReadData(
                    req.0,
                    tail.as_mut_ptr().cast(),
                    tail.len() as u32,
                    &mut n,
                ))?;
                if n == 0 {
                    response.truncate(used);
                    return Ok(response);
                }
                used += n as usize;
            }
            Err(io::ErrorKind::InvalidData.into())
        }
    }
}
