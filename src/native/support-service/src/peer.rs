//! Attest the connected Windows process once, retaining the handle against PID reuse.
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{FILETIME, LocalFree, WAIT_TIMEOUT},
    Globalization::{CSTR_EQUAL, CompareStringOrdinal},
    Security::{Authorization::ConvertSidToStringSidW, *},
    System::{
        Pipes::{GetNamedPipeClientProcessId, GetNamedPipeClientSessionId},
        Threading::*,
    },
};

pub(super) struct Peer {
    process: OwnedHandle,
    pub pid: u32,
    pub ticks: i64,
    pub session: u32,
    pub sid: Vec<u16>,
    pub image: Vec<u16>,
}

// Workers are exact snapshots, including the process birth time. The registered
// desktop instead has a provisioned, canonical path and SID across launches.
#[repr(C)]
pub(super) struct Identity {
    pid: i32,
    session: i32,
    ticks: i64,
    sid: *const u16,
    image: *const u16,
    sid_len: i32,
    image_len: i32,
}

/// # Safety
/// The service pins both records and their length-delimited UTF-16 fields for
/// the call. Only registered credentials are path-normalized and case-folded.
#[unsafe(no_mangle)]
pub(super) unsafe extern "system" fn rd_broker_identity(
    kind: i32,
    actual: &Identity,
    expected: &Identity,
) -> i32 {
    if actual.pid <= 0
        || actual.ticks <= 0
        || actual.session < 0
        || !(1..=256).contains(&actual.sid_len)
        || !(1..=32768).contains(&actual.image_len)
        || actual.sid_len != expected.sid_len
        || actual.image_len != expected.image_len
        || [actual.sid, actual.image, expected.sid, expected.image]
            .iter()
            .any(|p| p.is_null())
    {
        return 0;
    }
    let (sid, image, target_sid, target_image) = unsafe {
        use std::slice::from_raw_parts;
        (
            from_raw_parts(actual.sid, actual.sid_len as usize),
            from_raw_parts(actual.image, actual.image_len as usize),
            from_raw_parts(expected.sid, expected.sid_len as usize),
            from_raw_parts(expected.image, expected.image_len as usize),
        )
    };
    if sid.contains(&0) || image.contains(&0) || sid != target_sid || image != target_image {
        return 0;
    }
    i32::from(match kind {
        1 => {
            actual.pid == expected.pid
                && actual.ticks == expected.ticks
                && actual.session == expected.session
                && sid.iter().copied().eq("S-1-5-18".encode_utf16())
        }
        2 => actual.session > 0,
        _ => false,
    })
}

pub(super) fn token_sid(token: &OwnedHandle, session: u32) -> Option<Vec<u16>> {
    #[repr(C)]
    struct User {
        token: TOKEN_USER,
        storage: [u8; SECURITY_MAX_SID_SIZE as usize],
    }

    unsafe {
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

        Some(sid)
    }
}

fn installed_image(image: &[u16], application: &[u16]) -> bool {
    let Some(image) = image.strip_suffix(&[0]) else {
        return false;
    };
    if !(1..=32768).contains(&application.len())
        || image.len() != application.len()
        || application.contains(&0)
    {
        return false;
    }
    let len = application.len() as i32;
    unsafe { CompareStringOrdinal(image.as_ptr(), len, application.as_ptr(), len, 1) == CSTR_EQUAL }
}

impl Peer {
    pub(super) fn at_console(&self, application: &[u16]) -> bool {
        if self.session == 0 || !installed_image(&self.image, application) {
            return false;
        }
        let mut session = 0;
        let mut sid = [0; 256];
        // Both token SIDs include the terminating NUL.
        unsafe {
            crate::wts::rd_console_identity(&mut session, &mut sid) == 0
                && session as u32 == self.session
                && sid[0] != 0
                && sid.split_inclusive(|&c| c == 0).next() == Some(self.sid.as_slice())
                && WaitForSingleObject(self.process.as_raw_handle(), 0) == WAIT_TIMEOUT
        }
    }

    pub(super) fn same_process(&self, other: &Self) -> bool {
        self.pid == other.pid
            && self.ticks == other.ticks
            && self.session == other.session
            && self.sid == other.sid
            && self.image == other.image
    }

    pub fn verify(pipe: &OwnedHandle) -> Option<Self> {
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
            let sid = token_sid(&token, session)?;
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
                process,
                pid,
                ticks,
                session,
                sid,
                image,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_path_only_ignores_case() {
        let image: Vec<_> = "C:\\RD.exe\0".encode_utf16().collect();
        let matches = |s: &str| installed_image(&image, &s.encode_utf16().collect::<Vec<_>>());
        assert!(matches(r"c:\rd.EXE"));
        assert!(!matches(r"D:\RD.exe"));
        assert!(!matches("C:\\RD.exe\0"));
    }

    fn identity(sid: &[u16], path: &[u16]) -> Identity {
        Identity {
            pid: 125,
            session: 1,
            ticks: 10000,
            sid: sid.as_ptr(),
            image: path.as_ptr(),
            sid_len: sid.len() as i32,
            image_len: path.len() as i32,
        }
    }

    #[test]
    fn worker_requires_same_system_process_and_birth_time() {
        let system: Vec<_> = "S-1-5-18".encode_utf16().collect();
        let user: Vec<_> = "S-1-5-21".encode_utf16().collect();
        let path: Vec<_> = r"C:\RD.exe".encode_utf16().collect();
        let worker = identity(&system, &path);
        let check = |a: &Identity, b: &Identity| unsafe { rd_broker_identity(1, a, b) };
        assert_eq!(check(&worker, &worker), 1);
        let machine = Identity {
            session: 0,
            ..worker
        };
        assert_eq!(check(&machine, &machine), 1);
        assert_eq!(check(&machine, &worker), 0);
        assert_eq!(check(&Identity { pid: 126, ..worker }, &worker), 0);
        assert_eq!(
            check(
                &Identity {
                    ticks: 10001,
                    ..worker
                },
                &worker
            ),
            0
        );
        let desktop = identity(&user, &path);
        assert_eq!(check(&desktop, &desktop), 0);
    }

    #[test]
    fn registration_requires_interactive_session_and_both_provisioned_fields() {
        let sid: Vec<_> = "S-1-5-21-1".encode_utf16().collect();
        let other: Vec<_> = "S-1-5-21-2".encode_utf16().collect();
        let path: Vec<_> = r"C:\RD.EXE".encode_utf16().collect();
        let wrong: Vec<_> = r"D:\RD.EXE".encode_utf16().collect();
        let registered = Identity {
            pid: 0,
            ticks: 0,
            session: 0,
            ..identity(&sid, &path)
        };
        let actual = identity(&sid, &path);
        let check = |peer: &Identity| unsafe { rd_broker_identity(2, peer, &registered) };
        assert_eq!(check(&actual), 1);
        assert_eq!(
            check(&Identity {
                session: 0,
                ..actual
            }),
            0
        );
        assert_eq!(check(&identity(&other, &path)), 0);
        assert_eq!(check(&identity(&sid, &wrong)), 0);
        assert_eq!(
            check(&Identity {
                sid_len: -1,
                ..actual
            }),
            0
        );
        assert_eq!(unsafe { rd_broker_identity(0, &actual, &registered) }, 0);
    }
}
