//! Guarded upgrade operations. The trusted host owns path validation and opens
//! synchronous handles. Nothing here resolves a filename or starts a process.
use std::{
    fs::File,
    io,
    mem::ManuallyDrop,
    os::windows::io::{FromRawHandle, RawHandle},
};

const WAIT: i32 = 0;
const RESTORE: i32 = 1;
const FINISH: i32 = 2;

// The broker's durable completion wins even if the installer subsequently
// died, timed out, or requested cancellation before the marker was moved.
#[unsafe(no_mangle)]
pub extern "system" fn rd_install_decide(
    completed: i32,
    cancelled: i32,
    expected_start: i64,
    observed_start: i64,
    deadline: i64,
    now: i64,
) -> i32 {
    if completed == 1 {
        FINISH
    } else if cancelled != 0
        || expected_start <= 0
        || observed_start != expected_start
        || now >= deadline
    {
        RESTORE
    } else {
        WAIT
    }
}

fn copy(input: &mut File, output: &mut File) -> io::Result<()> {
    let size = input.metadata()?.len();
    if io::copy(input, output)? != size || output.metadata()?.len() != size {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    output.sync_all()
}

/// # Safety
/// Caller lends distinct, synchronous file handles positioned at byte zero
/// (read-only source, newly truncated destination) for this call only.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_install_copy(input: RawHandle, output: RawHandle) -> i32 {
    if input.is_null() || output.is_null() || input == output {
        return 87;
    }
    let mut source = ManuallyDrop::new(unsafe { File::from_raw_handle(input) });
    let mut target = ManuallyDrop::new(unsafe { File::from_raw_handle(output) });
    copy(&mut source, &mut target).map_or_else(|e| e.raw_os_error().unwrap_or(13), |()| 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::windows::io::AsRawHandle};

    #[test]
    fn completion_wins_and_reused_pids_cannot_keep_an_upgrade_alive() {
        assert_eq!(rd_install_decide(0, 0, 45, 45, 100, 99), WAIT);
        assert_eq!(rd_install_decide(0, 0, 45, 45, 100, 100), RESTORE);
        assert_eq!(rd_install_decide(0, 0, 45, 46, 100, 99), RESTORE);
        assert_eq!(rd_install_decide(0, 0, 45, 0, 100, 99), RESTORE);
        assert_eq!(rd_install_decide(0, 1, 45, 45, 100, 99), RESTORE);
        assert_eq!(rd_install_decide(1, 1, 45, 0, 100, 101), FINISH);
    }

    #[test]
    fn durable_snapshot_keeps_ownership_with_the_caller() {
        let root = std::env::temp_dir().join(format!("rd-copy-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let data = vec![0x73; 130_003];
        fs::write(root.join("source"), &data).unwrap();
        {
            let from = File::open(root.join("source")).unwrap();
            let to = File::create(root.join("backup")).unwrap();
            assert_eq!(
                unsafe { rd_install_copy(from.as_raw_handle(), to.as_raw_handle()) },
                0
            );
            assert_eq!(from.metadata().unwrap().len(), to.metadata().unwrap().len());
        }
        assert_eq!(fs::read(root.join("backup")).unwrap(), data);
        fs::remove_file(root.join("source")).unwrap();
        fs::remove_file(root.join("backup")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
