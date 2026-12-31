//! Use the actual process token even when a calling thread is impersonating.
#[path = "account.rs"]
pub(crate) mod account;
pub(crate) use account::{folder, standard_token_sid};
use std::{
    os::windows::io::{FromRawHandle, OwnedHandle},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Security::{TOKEN_DUPLICATE, TOKEN_QUERY},
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

pub(crate) fn standard_sid() -> Option<String> {
    unsafe {
        let mut raw = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE, &mut raw) == 0 {
            return None;
        }
        let token = OwnedHandle::from_raw_handle(raw);
        standard_token_sid(&token)
    }
}
