//! Installer handoff between the original interactive account and the
//! administrator-approved, signed copy. Request fields cannot select paths.
use crate::{application, deployment, user_context::standard_token_sid};
use base64::{Engine, engine::general_purpose::STANDARD};
use rd_update_job::{
    Product, digest, digest_id, durable, legacy::process_start, pin_file, storage::Paths,
};
use serde::Deserialize;
use std::{
    ffi::OsString,
    io,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::null_mut,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions},
    runtime::{Builder, Runtime},
    time::{sleep, timeout},
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, LocalFree, WAIT_TIMEOUT},
    Security::{Authorization::*, *},
    Storage::FileSystem::SECURITY_IDENTIFICATION,
    System::{Pipes::GetNamedPipeServerProcessId, Threading::*},
};

const DENIED: io::ErrorKind = io::ErrorKind::PermissionDenied;
const DEADLINE: Duration = Duration::from_secs(180);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    expected_executable_sha256: String,
    registered_user_sid: String,
    requesting_process_id: u32,
    requesting_process_start_ticks: i64,
}

fn endpoint(name: &str) -> io::Result<String> {
    if !name.starts_with("RemoteDebugger-Setup-")
        || name.len() > 128
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(format!(r"\\.\pipe\{name}"))
}

fn server(name: &str, user_sid: &str) -> io::Result<NamedPipeServer> {
    // The SID is always read from our process token, never supplied on the
    // command line. An administrator may have approved under another account.
    protected_server(name, user_sid, true, true)
}

/// Only a local, verified user process can create the endpoint. Elevation is
/// exclusively for setup and never inherited by the interactive desktop.
pub(crate) fn protected_server(
    name: &str,
    user_sid: &str,
    setup: bool,
    first: bool,
) -> io::Result<NamedPipeServer> {
    if !user_sid.starts_with("S-1-")
        || !user_sid[4..]
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'-')
    {
        return Err(DENIED.into());
    }
    let administrators = if setup { "(A;;GA;;;BA)" } else { "" };
    let sddl: Vec<_> = format!("D:P(D;;GA;;;NU)(A;;GA;;;SY){administrators}(A;;GA;;;{user_sid})")
        .encode_utf16()
        .chain([0])
        .collect();
    let mut descriptor = null_mut();
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let result = ServerOptions::new()
            .first_pipe_instance(first)
            .max_instances(if setup { 1 } else { 40 })
            .reject_remote_clients(true)
            .in_buffer_size(if setup { 4096 } else { 65536 })
            .out_buffer_size(if setup { 4096 } else { 65536 })
            .create_with_security_attributes_raw(name, (&raw mut attributes).cast());
        LocalFree(descriptor);
        result
    }
}

async fn publish(name: &str) -> io::Result<i32> {
    let request = super::provision::provision_request()?;
    let mut pipe = server(name, request["registeredUserSid"].as_str().ok_or(DENIED)?)?;
    timeout(DEADLINE, async {
        pipe.connect().await?;
        rd_controller::wire::send(&mut pipe, &request).await?;
        Ok(i32::from(pipe.read_u8().await?))
    })
    .await?
}

async fn connect(name: &str) -> io::Result<NamedPipeClient> {
    loop {
        match ClientOptions::new()
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(name)
        {
            Err(error)
                if matches!(
                    error.raw_os_error().map(|n| n as u32),
                    Some(ERROR_PIPE_BUSY | ERROR_FILE_NOT_FOUND)
                ) =>
            {
                sleep(Duration::from_millis(25)).await
            }
            result => return result,
        }
    }
}

async fn receive(name: &str) -> io::Result<(NamedPipeClient, Request)> {
    let mut pipe = timeout(Duration::from_secs(60), connect(name)).await??;
    let mut owner = 0;
    if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut owner) } == 0 || owner == 0 {
        return Err(DENIED.into());
    }
    let size = pipe.read_u32().await?;
    if !(1..=4096).contains(&size) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut data = vec![0; size as usize];
    pipe.read_exact(&mut data).await?;
    let request: Request = serde_json::from_slice(&data)?;
    if request.requesting_process_id != owner {
        return Err(DENIED.into());
    }
    Ok((pipe, request))
}

fn requester(request: &Request, path: &Path) -> io::Result<OwnedHandle> {
    let pid = request.requesting_process_id;
    if !(1..=i32::MAX as u32).contains(&pid)
        || pid == std::process::id()
        || !digest_id(&request.expected_executable_sha256)
    {
        return Err(DENIED.into());
    }
    // Hold the original process object during all PID-based comparisons and
    // require it still to be alive before using its account for provisioning.
    unsafe {
        let raw = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let process = OwnedHandle::from_raw_handle(raw);
        let mut image = vec![0; 32768];
        let mut size = image.len() as u32;
        if QueryFullProcessImageNameW(raw, 0, image.as_mut_ptr(), &mut size) == 0
            || !OsString::from_wide(&image[..size as usize]).eq_ignore_ascii_case(path.as_os_str())
            || process_start(pid)? != Some(request.requesting_process_start_ticks)
        {
            return Err(DENIED.into());
        }
        let mut token = null_mut();
        if OpenProcessToken(raw, TOKEN_QUERY | TOKEN_DUPLICATE, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut session = 0u32;
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenSessionId,
            (&raw mut session).cast(),
            size_of_val(&session) as u32,
            &mut 0,
        ) == 0
            || session == 0
            || standard_token_sid(&token).as_deref() != Some(&request.registered_user_sid)
            || WaitForSingleObject(raw, 0) != WAIT_TIMEOUT
        {
            return Err(DENIED.into());
        }
        Ok(process)
    }
}

fn apply(request: Request, paths: &Paths, from_installer: bool) -> io::Result<i32> {
    let path = std::env::current_exe()?;
    durable::safe(&path)?;
    let image = pin_file(&path)?;
    let requester = requester(&request, &path)?;
    Product::inspect(&path, application::PUBLISHER)?;
    if digest(&image)? != request.expected_executable_sha256
        || unsafe { WaitForSingleObject(requester.as_raw_handle(), 0) } != WAIT_TIMEOUT
    {
        return Err(DENIED.into());
    }
    if paths.config().try_exists()? {
        if !from_installer {
            return Err(DENIED.into());
        }
        application::refresh()
    } else {
        application::provision(&request.registered_user_sid)
    }
}

fn ensure(runtime: &Runtime, name: &str, paths: &Paths) -> io::Result<i32> {
    let (mut pipe, request) =
        runtime.block_on(async { timeout(DEADLINE, receive(name)).await })??;
    // Service startup performs its own bounded connection check outside this
    // executor. Never retry provisioning if the result cannot be delivered.
    let result = apply(request, paths, true);
    let code = u8::try_from(*result.as_ref().unwrap_or(&2)).unwrap_or(2);
    runtime.block_on(async { timeout(Duration::from_secs(5), pipe.write_u8(code)).await })??;
    result
}

pub(crate) fn installer_request(args: &[String]) -> io::Result<i32> {
    let [action, input] = args else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let elevated = deployment::elevated()?;
    let paths = Paths::system()?;
    if action == "--support-provision" {
        if !elevated || input.len() > 8192 {
            return Err(DENIED.into());
        }
        let data = STANDARD
            .decode(input)
            .map_err(|_| io::ErrorKind::InvalidData)?;
        return apply(serde_json::from_slice(&data)?, &paths, false);
    }
    if !crate::host_launch::application_path(&paths.product) {
        return Err(DENIED.into());
    }
    let name = endpoint(input)?;
    let runtime = Builder::new_current_thread().enable_all().build()?;
    match (action.as_str(), elevated) {
        ("--installer-provision-request", false) => runtime.block_on(publish(&name)),
        ("--installer-ensure-support", true) => ensure(&runtime, &name, &paths),
        _ => Err(DENIED.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_pipe_cannot_redirect_the_handoff() {
        assert!(endpoint("RemoteDebugger-Setup-test.1").is_ok());
        for invalid in [
            r"\\remote\pipe\name",
            r"RemoteDebugger-Setup-..\x",
            "RemoteDebugger.Support.v1",
            "RemoteDebugger-Setup-name\0suffix",
        ] {
            assert!(endpoint(invalid).is_err());
        }
    }
}
