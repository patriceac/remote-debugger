use crate::Control;
use rd_device_proof::Identity;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr::null_mut,
    time::Duration,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use windows_sys::Win32::{
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    },
    System::Threading::CREATE_NO_WINDOW,
    UI::Shell::{CSIDL_PROGRAM_FILES, SHGetFolderPathW},
};
use zeroize::Zeroizing;

const HELPER: &str = "RemoteDebugger.UpdateJob.exe";
const PIN: &str = env!("JOB_SHA256");

pub struct Install(PathBuf);

fn require_normal(metadata: fs::Metadata) -> io::Result<()> {
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

fn open(path: &Path, share: u32) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .share_mode(share)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    require_normal(file.metadata()?)?;
    Ok(file)
}

impl Install {
    pub fn open() -> io::Result<Self> {
        let mut path = [0u16; 260];
        let result = unsafe {
            SHGetFolderPathW(
                null_mut(),
                CSIDL_PROGRAM_FILES as i32,
                null_mut(),
                0,
                path.as_mut_ptr(),
            )
        };
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
        let end = path
            .iter()
            .position(|v| *v == 0)
            .ok_or(io::ErrorKind::InvalidData)?;
        let program_files = PathBuf::from(OsString::from_wide(&path[..end]));
        let install = Self(program_files.join(r"RemoteDebugger\Updater"));
        let expected = install.0.join("RemoteDebugger.Updater.exe");
        if !std::env::current_exe()?
            .as_os_str()
            .eq_ignore_ascii_case(expected.as_os_str())
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        install.validate()?;
        require_normal(fs::symlink_metadata(expected)?)?;
        install.pinned_helper()?;
        Ok(install)
    }

    pub fn validate(&self) -> io::Result<()> {
        for path in self.0.join("Private").ancestors().take(4) {
            require_normal(fs::symlink_metadata(path)?)?;
        }
        Ok(())
    }

    pub fn exists(&self, name: &str) -> bool {
        self.0.join(name).exists()
    }

    pub fn remove(&self, name: &str) {
        let _ = fs::remove_file(self.0.join(name));
    }

    pub fn read(&self, name: &str, max: usize) -> io::Result<Vec<u8>> {
        let mut file = open(&self.0.join(name), FILE_SHARE_READ | FILE_SHARE_DELETE)?;
        let length = file.metadata()?.len();
        if length > max as u64 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut data = vec![0; length as usize];
        file.read_exact(&mut data)?;
        Ok(data)
    }

    pub fn identity(&self) -> io::Result<Identity> {
        let pfx = Zeroizing::new(self.read(r"Private\feed.pfx", 1024 * 1024)?);
        Identity::from_pfx(&pfx)
    }

    pub fn matches(&self, name: &str, fingerprint: &str) -> bool {
        self.read(name, 64)
            .is_ok_and(|bytes| bytes == fingerprint.as_bytes())
    }

    // Same durable replace protocol as the original updater. All names are
    // fixed by the service; there are no paths supplied by the feed.
    pub fn save(&self, name: &str, data: &[u8]) -> io::Result<()> {
        self.validate()?;
        let dest = self.0.join(name);
        let tmp = self.0.join(format!("{name}.new"));
        let mut f = File::options()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&tmp)?;
        require_normal(f.metadata()?)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let ok = unsafe {
            MoveFileExW(
                wide(&tmp).as_ptr(),
                wide(&dest).as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn record(&self, name: &str, error: io::Error) {
        // The transaction already wrote a detailed report or was cancelled.
        if error.kind() == io::ErrorKind::Interrupted {
            return;
        }
        let report = json!({
            "at": OffsetDateTime::now_utc().format(&Rfc3339).ok(),
            "error": format!("{:?}", error.kind()),
            "code": error.raw_os_error(),
        });
        let _ = self.save(name, report.to_string().as_bytes());
    }

    fn pinned_helper(&self) -> io::Result<File> {
        let mut file = open(&self.0.join(HELPER), FILE_SHARE_READ)?;
        let mut hash = Sha256::new();
        io::copy(&mut file, &mut hash)?;
        if format!("{:X}", hash.finalize()) != PIN {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(file)
    }

    pub fn job(&self, action: &'static str, control: &Control) -> io::Result<i32> {
        self.validate()?;
        // Deny writes and replacement between verification and startup.
        let _pinned = self.pinned_helper()?;
        if control.stopped() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut child = Command::new(self.0.join(HELPER))
            .arg(action)
            .current_dir(&self.0)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if control.stopped() {
                break child.wait()?; // wait closes stdin before waiting
            }
            control.wait(Duration::from_millis(250), false);
        };
        match status.code() {
            Some(code @ (0 | 10 | 11 | 12)) => Ok(code),
            Some(2) => Err(io::ErrorKind::Interrupted.into()),
            _ => Err(io::Error::other("signed update job failed")),
        }
    }
}
