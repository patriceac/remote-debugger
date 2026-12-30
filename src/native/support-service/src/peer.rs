//! Attest the connected Windows process once, retaining the handle against PID reuse.
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{FILETIME, LocalFree, WAIT_TIMEOUT},
    Security::{Authorization::ConvertSidToStringSidW, *},
    System::{
        Pipes::{GetNamedPipeClientProcessId, GetNamedPipeClientSessionId},
        Threading::*,
    },
};

pub(super) struct Peer {
    _process: OwnedHandle,
    pub pid: u32,
    pub ticks: i64,
    pub session: u32,
    pub sid: Vec<u16>,
    pub image: Vec<u16>,
}

impl Peer {
    pub fn verify(pipe: &OwnedHandle) -> Option<Self> {
        #[repr(C)]
        struct User {
            token: TOKEN_USER,
            storage: [u8; SECURITY_MAX_SID_SIZE as usize],
        }
        // The connected pipe and process stay open during all kernel queries.
        unsafe {
            let (mut pid, mut session) = (0, 0);
            if GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut pid) == 0
                || GetNamedPipeClientSessionId(pipe.as_raw_handle(), &mut session) == 0
                || !(1..=i32::MAX as u32).contains(&pid)
                || session > i32::MAX as u32
            {
                return None;
            }
            let raw = OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            );
            if raw.is_null() {
                return None;
            }
            let process = OwnedHandle::from_raw_handle(raw);
            let mut times = [FILETIME::default(); 4];
            let mut token = null_mut();
            if GetProcessTimes(
                raw,
                &mut times[0],
                &mut times[1],
                &mut times[2],
                &mut times[3],
            ) == 0
                || OpenProcessToken(raw, TOKEN_QUERY, &mut token) == 0
            {
                return None;
            }
            let token = OwnedHandle::from_raw_handle(token);
            let mut actual = u32::MAX;
            let mut size = 0;
            let mut user: User = std::mem::zeroed();
            if GetTokenInformation(
                token.as_raw_handle(),
                TokenSessionId,
                (&raw mut actual).cast(),
                4,
                &mut size,
            ) == 0
                || actual != session
                || GetTokenInformation(
                    token.as_raw_handle(),
                    TokenUser,
                    (&raw mut user).cast(),
                    size_of::<User>() as u32,
                    &mut size,
                ) == 0
            {
                return None;
            }
            let mut text = null_mut();
            if ConvertSidToStringSidW(user.token.User.Sid, &mut text) == 0 {
                return None;
            }
            let mut n = 0;
            while *text.add(n) != 0 {
                n += 1;
            }
            let sid = std::slice::from_raw_parts(text, n + 1).to_vec();
            LocalFree(text.cast());
            let mut image = vec![0u16; 32769];
            let mut count = 32768;
            if QueryFullProcessImageNameW(raw, 0, image.as_mut_ptr(), &mut count) == 0
                || count == 0
                || WaitForSingleObject(raw, 0) != WAIT_TIMEOUT
            {
                return None;
            }
            image.truncate(count as usize + 1);
            // Preserve .NET UTC ticks so the exact existing supervised-worker record matches.
            let ticks = ((i64::from(times[0].dwHighDateTime) << 32)
                | i64::from(times[0].dwLowDateTime))
            .checked_add(504911232000000000)?;
            Some(Self {
                _process: process,
                pid,
                ticks,
                session,
                sid,
                image,
            })
        }
    }
}
