//! The Windows host is a GUI executable. Retain inherited pipes when the
//! caller has redirected output and attach to the parent for a console run.
use std::io::{self, Write};
use windows_sys::Win32::{
    Foundation::INVALID_HANDLE_VALUE,
    System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE},
};

pub(super) fn attach() {
    unsafe {
        let output = GetStdHandle(STD_OUTPUT_HANDLE);
        if output.is_null() || output == INVALID_HANDLE_VALUE {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

pub(super) fn write(text: &str) -> bool {
    let mut output = io::stdout().lock();
    output
        .write_all(text.as_bytes())
        .and_then(|_| output.flush())
        .is_ok()
}
