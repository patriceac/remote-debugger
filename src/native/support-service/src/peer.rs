//! Attest the connected Windows process once, retaining the handle against PID reuse.
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{FILETIME, WAIT_TIMEOUT},
    Globalization::{CSTR_EQUAL, CompareStringOrdinal},
    Security::*,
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

impl crate::Caller {
    /// A worker is bound to the exact SYSTEM child, including its creation time.
    pub fn same_worker(&self, owner: &Self) -> bool {
        self.pid != 0 && self.ticks > 0 && self.sid == "S-1-5-18" && self == owner
    }
}

fn registered(session: u32, actual: &[u16], image: &[u16], sid: &str, application: &[u16]) -> bool {
    session > 0
        && !sid.is_empty()
        && sid != "S-1-5-18"
        && actual.iter().copied().eq(sid.encode_utf16().chain([0]))
        && installed_image(image, application)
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
    pub(super) fn process_handle(&self) -> std::io::Result<OwnedHandle> {
        self.process.try_clone()
    }

    pub(super) fn alive(&self) -> bool {
        unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) == WAIT_TIMEOUT }
    }

    pub(super) fn registered(&self, sid: &str, application: &[u16]) -> bool {
        registered(self.session, &self.sid, &self.image, sid, application)
    }

    pub(super) fn caller(&self) -> Option<crate::Caller> {
        Some(crate::Caller {
            pid: self.pid,
            ticks: self.ticks,
            session: self.session,
            sid: String::from_utf16(self.sid.strip_suffix(&[0])?).ok()?,
            image: String::from_utf16(self.image.strip_suffix(&[0])?)
                .ok()?
                .into(),
        })
    }

    pub(super) fn at_console(&self, application: &[u16]) -> bool {
        if self.session == 0 || !installed_image(&self.image, application) {
            return false;
        }
        let mut session = 0;
        let mut sid = [0; 256];
        // Both token SIDs include the terminating NUL.
        crate::wts::rd_console_identity(&mut session, &mut sid) == 0
            && session as u32 == self.session
            && sid[0] != 0
            && sid.split_inclusive(|&c| c == 0).next() == Some(self.sid.as_slice())
            && self.alive()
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
            let sid = crate::wts::token_sid(&token, session)?;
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

    #[test]
    fn worker_requires_same_system_process_and_birth_time() {
        let owner = crate::Caller {
            pid: 125,
            session: 0,
            ticks: 10000,
            sid: "S-1-5-18".into(),
            image: r"C:\RD.exe".into(),
        };
        assert!(owner.same_worker(&owner));
        for other in [
            crate::Caller {
                pid: 126,
                ..owner.clone()
            },
            crate::Caller {
                ticks: 10001,
                ..owner.clone()
            },
            crate::Caller {
                session: 1,
                ..owner.clone()
            },
            crate::Caller {
                image: r"C:\other.exe".into(),
                ..owner.clone()
            },
            crate::Caller {
                sid: "S-1-5-21-1".into(),
                ..owner.clone()
            },
        ] {
            assert!(!other.same_worker(&owner));
        }
    }

    #[test]
    fn registration_requires_interactive_session_and_both_provisioned_fields() {
        let sid: Vec<_> = "S-1-5-21-1\0".encode_utf16().collect();
        let image: Vec<_> = "C:\\RD.exe\0".encode_utf16().collect();
        let check = |session, expected, path: &str| {
            registered(
                session,
                &sid,
                &image,
                expected,
                &path.encode_utf16().collect::<Vec<_>>(),
            )
        };
        assert!(check(1, "S-1-5-21-1", r"c:\rd.EXE"));
        assert!(!check(0, "S-1-5-21-1", r"C:\RD.exe"));
        assert!(!check(1, "S-1-5-21-2", r"C:\RD.exe"));
        assert!(!check(1, "S-1-5-21-1", r"C:\other.exe"));
    }
}
