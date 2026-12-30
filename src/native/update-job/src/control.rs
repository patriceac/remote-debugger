use crate::require;
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType, ReadFile},
        System::{
            Console::{GetStdHandle, STD_INPUT_HANDLE},
            Power::*,
            Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0},
        },
    },
    core::w,
};

pub struct Stop(Arc<AtomicBool>);

impl Stop {
    pub fn parent_pipe() -> io::Result<Self> {
        let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        require(
            !handle.is_null()
                && handle != INVALID_HANDLE_VALUE
                && unsafe { GetFileType(handle) } == FILE_TYPE_PIPE,
        )?;
        let stop = Self(Arc::new(AtomicBool::new(false)));
        let stopped = stop.0.clone();
        let owner = thread::current();
        let address = handle as usize;
        // The parent owns the only writer. Any byte, EOF or read error
        // cancels the next cancellable step. No command data is read here.
        thread::Builder::new().spawn(move || {
            unsafe {
                ReadFile(address as *mut _, &mut 0u8, 1, &mut 0, null_mut());
            }
            stopped.store(true, Ordering::Release);
            owner.unpark();
        })?;
        Ok(stop)
    }
    pub fn check(&self) -> io::Result<()> {
        if self.0.load(Ordering::Acquire) {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            Ok(())
        }
    }
    pub fn wait_minute(&self) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            self.check()?;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            thread::park_timeout(left);
        }
    }
}

pub struct Awake(OwnedHandle);
impl Awake {
    /// A Windows policy refusing the optional sleep request never prevents a repair.
    pub fn request() -> Option<Self> {
        let context = REASON_CONTEXT {
            Version: 0,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: w!(
                    "Remote Debugger is downloading or applying a signed update."
                )
                .cast_mut(),
            },
        };
        unsafe {
            let handle = PowerCreateRequest(&context);
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                return None;
            }
            let handle = OwnedHandle::from_raw_handle(handle);
            if PowerSetRequest(handle.as_raw_handle(), PowerRequestSystemRequired) == 0 {
                return None;
            }
            Some(Self(handle))
        }
    }
}
impl Drop for Awake {
    fn drop(&mut self) {
        unsafe {
            PowerClearRequest(self.0.as_raw_handle(), PowerRequestSystemRequired);
        }
    }
}
