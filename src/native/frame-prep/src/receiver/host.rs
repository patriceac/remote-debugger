//! Launch and lifetime of the registered interactive receiver. Pipe
//! ownership is proved by the signed broker. No launch switch proves access.
use crate::{host_launch::application_path, startup::single_instance};
use serde_json::{Value, json};
use std::{io, path::Path};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

type Invoke<'a> = dyn Fn(&Value) -> io::Result<Value> + 'a;

pub(crate) fn candidate(args: &[String], root: &Path) -> bool {
    let [startup, flag, requested, local] = args else {
        return false;
    };
    startup == "--startup"
        && flag == "--data-root"
        && local == "--local-request"
        && !requested.trim().is_empty()
        && root
            .as_os_str()
            .eq_ignore_ascii_case(std::ffi::OsStr::new(requested))
}

pub(crate) fn parent() -> io::Result<i32> {
    // PROCESS_BASIC_INFORMATION contains six native-width fields, including
    // UniqueProcessId and InheritedFromUniqueProcessId as its final two.
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationProcess(
            process: *mut std::ffi::c_void,
            kind: u32,
            info: *mut usize,
            size: u32,
            written: *mut u32,
        ) -> i32;
    }
    let mut fields = [0usize; 6];
    let size = size_of_val(&fields) as u32;
    let mut written = 0;
    // SAFETY: pseudo-handle for this process and a fixed output buffer.
    if unsafe {
        NtQueryInformationProcess(
            GetCurrentProcess(),
            0,
            fields.as_mut_ptr(),
            size,
            &mut written,
        )
    } != 0
        || written != size
        || fields[4] != std::process::id() as usize
        || fields[5] == 0
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    i32::try_from(fields[5]).map_err(|_| io::ErrorKind::PermissionDenied.into())
}

pub(crate) fn registered(installed: bool, invoke: &Invoke<'_>) -> io::Result<i32> {
    if !installed
        || !application_path(&rd_local_api::product()?)
        || invoke(&json!({"action":"ReceiverParent","pid":parent()?}))? != true
    {
        return Ok(3);
    }
    let slot = format!("{}.RegisteredReceiver", rd_local_api::desktop_mutex()?);
    let Some(_owner) = single_instance(&slot)? else {
        return Ok(0);
    };
    // Keep the slot while claiming, while serving and through agent disposal.
    let access = invoke(&json!({"action":"ReceiverAccess"}))?;
    if access["protected"] != true
        || access["removed"] != false
        || !(access["admin"] == false || access["admin"] == true && access["maintenance"] == true)
        || access["pending"] != false
    {
        return Ok(3);
    }
    if invoke(&json!({"action":"ReceiverClaim"}))? != true {
        return Ok(3);
    }
    Ok(if invoke(&json!({"action":"ReceiverNotice"}))? == true {
        0
    } else {
        3
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registered_launch_needs_exact_arguments() {
        let args =
            ["--startup", "--data-root", "C:\\Profile", "--local-request"].map(str::to_owned);
        assert!(candidate(&args, Path::new("c:\\PROFILE")));
        assert!(!candidate(&args, Path::new("c:\\profile2")));
        assert!(!candidate(&args[..3], Path::new("C:\\Profile")));
    }
}
