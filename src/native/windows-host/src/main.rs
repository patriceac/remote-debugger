#![windows_subsystem = "windows"]
use std::{io, ptr, slice};
use windows_sys::Win32::System::LibraryLoader::{
    FindResourceW, LoadResource, LockResource, SizeofResource,
};
const RT_RCDATA: *const u16 = 10usize as _;
include!("../payload.rs");

fn payload(name: &str) -> io::Result<&'static [u8]> {
    let index = PAYLOAD
        .iter()
        .position(|key| key.eq_ignore_ascii_case(name))
        .ok_or(io::ErrorKind::NotFound)?;
    // A null module selects the executable. Windows keeps its resource section
    // mapped and read-only for the entire process lifetime.
    unsafe {
        let module = ptr::null_mut();
        let entry = FindResourceW(module, (BASE_ID + index) as *const u16, RT_RCDATA);
        if entry.is_null() {
            return Err(io::Error::last_os_error());
        }
        let length = SizeofResource(module, entry) as usize;
        let resource = LoadResource(module, entry);
        if length == 0 || resource.is_null() {
            return Err(io::Error::last_os_error());
        }
        let data = LockResource(resource);
        if data.is_null() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(slice::from_raw_parts(data.cast::<u8>(), length))
    }
}

fn main() {
    let args = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string())
        .collect::<Result<Vec<_>, _>>();
    let Ok(args) = args else {
        std::process::exit(2)
    };
    let code = rd_frame_prep::windows_main(args, &payload);
    std::process::exit(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_fixed_application_resources_can_be_loaded() {
        assert!(payload(r"..\RemoteDebugger.Updater.exe").is_err());
        assert!(payload("RemoteDebugger.exe").is_err());
        assert!(payload("").is_err());
        for (i, key) in PAYLOAD.iter().enumerate() {
            assert!(!PAYLOAD[..i].contains(key));
        }
    }
}
