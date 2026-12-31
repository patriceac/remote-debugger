//! Fixed operations in the service only. The existing broker owns the
//! verified image lease and approved caller throughout these calls.
use crate::{
    user_context::standard_token_sid,
    wts::{self, launch::*},
};
use std::{io, os::windows::io::OwnedHandle};
use windows_sys::Win32::Foundation::ERROR_NO_TOKEN;

pub(super) fn software_worker(session: i32, sid: &str, order: &str) -> io::Result<OwnedHandle> {
    if !hex_id(order) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let no_user = || io::Error::from_raw_os_error(ERROR_NO_TOKEN as i32);
    let user = wts::user_token(session, sid).map_err(|_| no_user())?;
    if standard_token_sid(&user).as_deref() != Some(sid) {
        return Err(denied());
    }
    let primary = duplicate(&user)?;
    let dir = product()?;
    if !wts::unlocked(session, sid) {
        return Err(no_user());
    }
    Ok(start(&primary, &["--user-software", order], &dir)?.1)
}
