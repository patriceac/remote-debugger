//! Only the explicit provision command may request Windows administrator
//! consent. Existing installations are repaired through their registered broker.
use super::status;
use crate::{installer::DEBUGGER, user_context::standard_sid};
use base64::{Engine, engine::general_purpose::STANDARD};
use rd_update_job::{Product, digest, legacy::process_start, pin_file};
use serde_json::{Value, json};
use std::{
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    thread,
    time::Duration,
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_CANCELLED, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{GetExitCodeProcess, WaitForSingleObject},
        UI::{Shell::*, WindowsAndMessaging::SW_SHOWNORMAL},
    },
    w,
};

pub(crate) fn provision_request() -> io::Result<Value> {
    let path = std::env::current_exe()?;
    let image = pin_file(&path)?;
    Product::inspect(&path, DEBUGGER)?;
    let sid = standard_sid().ok_or(io::ErrorKind::PermissionDenied)?;
    let pid = std::process::id();
    let ticks = process_start(pid)?.ok_or(io::ErrorKind::NotFound)?;
    Ok(
        json!({"expectedExecutableSha256":digest(image)?,"registeredUserSid":sid,
        "requestingProcessId":pid,"requestingProcessStartTicks":ticks}),
    )
}

fn launch(path: &Path) -> io::Result<OwnedHandle> {
    let _image = pin_file(path)?;
    let args = STANDARD.encode(serde_json::to_vec(&provision_request()?)?);
    let args: Vec<_> = format!("--support-provision {args}")
        .encode_utf16()
        .chain([0])
        .collect();
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let file = wide(path);
    let dir = wide(path.parent().ok_or(io::ErrorKind::InvalidInput)?);
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: file.as_ptr(),
        lpParameters: args.as_ptr(),
        lpDirectory: dir.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    if unsafe { ShellExecuteExW(&mut launch) } == 0 {
        let error = io::Error::last_os_error();
        return Err(if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
            io::ErrorKind::Interrupted.into()
        } else {
            error
        });
    }
    if launch.hProcess.is_null() {
        return Err(io::Error::other(
            "Windows did not start the support provisioner.",
        ));
    }
    // SEE_MASK_NOCLOSEPROCESS transfers the returned handle to the caller.
    Ok(unsafe { OwnedHandle::from_raw_handle(launch.hProcess) })
}

pub(super) fn apply(cancelled: &dyn Fn() -> bool) -> io::Result<Value> {
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let path = std::env::current_exe()?;
    let child = launch(&path)?;
    loop {
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        match unsafe { WaitForSingleObject(child.as_raw_handle(), 100) } {
            WAIT_OBJECT_0 => break,
            WAIT_TIMEOUT => continue,
            _ => return Err(io::Error::last_os_error()),
        }
    }
    let mut code = 0;
    if unsafe { GetExitCodeProcess(child.as_raw_handle(), &mut code) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if code != 0 {
        return Err(io::Error::other(format!(
            "Support service provisioning failed (exit code {code}). No privileged capability was reported as ready."
        )));
    }
    let installed = rd_local_api::product()?.join("RemoteDebugger.exe");
    if !path.as_os_str().eq_ignore_ascii_case(installed.as_os_str()) {
        let product = Product::inspect(&installed, DEBUGGER)?;
        return Ok(json!({"availability":"IdentityRejected","provisioned":true,
            "available":false,"identityVerified":false,"firewallReady":false,
            "requiresAdministratorConsent":false,"interactiveInputAvailable":false,
            "message":"Privileged support was provisioned. Launch the signed application shown in registeredApplicationPath.",
            "registeredApplicationPath":installed,"publisherThumbprint":DEBUGGER,"serviceVersion":product.version}));
    }
    for _ in 0..30 {
        let current = status(cancelled)?;
        if current["available"] == true {
            return Ok(current);
        }
        thread::sleep(Duration::from_millis(250));
    }
    status(cancelled)
}
