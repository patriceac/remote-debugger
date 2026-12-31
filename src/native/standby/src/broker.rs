//! Transfer the accepted connection, never plaintext or an authorization decision.
//! The existing session engine still does mutual TLS, pairing and consent.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    net::TcpStream,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    ptr::null_mut,
    thread,
    time::{Duration, Instant},
};
use windows_service::{
    service::{Service, ServiceAccess, ServiceState},
    service_manager::{ServiceManager, ServiceManagerAccess},
};
use windows_sys::Win32::{
    Storage::FileSystem::{SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT},
    System::Pipes::{GetNamedPipeServerProcessId, PeekNamedPipe},
};

const PIPE: &str = r"\\.\pipe\RemoteDebugger.Standby.v1";

pub enum Pending {
    Tcp(TcpStream),
    Relay {
        channel: String,
        controller_ip: String,
    },
}

#[derive(Default)]
pub struct Status {
    pub connected: bool,
    pub public_ip: String,
    pub fingerprint: String,
    pub support_id: String,
}

pub struct Broker(Service);

impl Broker {
    pub fn open() -> windows_service::Result<Self> {
        let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
        manager
            .open_service(
                "RemoteDebuggerSupport",
                ServiceAccess::START | ServiceAccess::QUERY_STATUS,
            )
            .map(Self)
    }

    pub fn wake(&self) {
        if self
            .0
            .query_status()
            .is_ok_and(|s| s.current_state == ServiceState::Stopped)
        {
            let _ = self.0.start::<&str>(&[]);
        }
    }

    /// The SCM attests the pipe server. Only that broker knows which live
    /// session-zero child has completed the existing unattended.attach checks.
    pub fn deliver(&self, status: &Status, pending: Option<&Pending>) -> io::Result<bool> {
        let service = self.0.query_status().map_err(io::Error::other)?;
        if service.current_state != ServiceState::Running {
            return Ok(false);
        }
        let mut pipe = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION)
            .open(PIPE)?;
        let mut pid = 0;
        if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } == 0
            || pid == 0
            || Some(pid) != service.process_id
            || self.0.query_status().map_err(io::Error::other)?.process_id != Some(pid)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let worker = u32::from_le_bytes(read_small(&mut pipe)?);
        if worker == 0 {
            return Ok(false);
        }
        let mut packet = json!({
            "worker":worker, "fingerprint":status.fingerprint, "supportId":status.support_id,
            "connected":status.connected, "publicIp":status.public_ip
        });
        match pending {
            Some(Pending::Tcp(socket)) => {
                packet["socket"] = STANDARD
                    .encode(rd_receiver::handoff::duplicate(socket, worker)?)
                    .into()
            }
            Some(Pending::Relay {
                channel,
                controller_ip,
            }) => {
                packet["channel"] = channel.clone().into();
                packet["controllerIp"] = controller_ip.clone().into();
            }
            None => (),
        }
        let body = serde_json::to_vec(&packet)?;
        if body.len() > 4096 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut frame = (body.len() as u32).to_be_bytes().to_vec();
        frame.extend(body);
        pipe.write_all(&frame)?;
        // Once the message was written an interrupted ACK must not replay it.
        Ok(read_small::<1>(&mut pipe).unwrap_or([1]) == [1])
    }
}

fn read_small<const N: usize>(pipe: &mut File) -> io::Result<[u8; N]> {
    let end = Instant::now() + Duration::from_secs(2);
    let mut data = [0u8; N];
    loop {
        let mut available = 0;
        if unsafe {
            PeekNamedPipe(
                pipe.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if available as usize >= N {
            pipe.read_exact(&mut data)?;
            return Ok(data);
        }
        if Instant::now() >= end {
            return Err(io::ErrorKind::TimedOut.into());
        }
        thread::sleep(Duration::from_millis(2));
    }
}
