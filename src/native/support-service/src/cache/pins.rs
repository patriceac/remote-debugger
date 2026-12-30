//! Keep cache ancestors stable and validate a complete bundle before marking
//! any of its handles for deletion. Dropping uncommitted pins only closes them.
use std::{
    ffi::OsString,
    fs::File,
    io::{self, ErrorKind::PermissionDenied},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_TYPE_DISK,
    FileDispositionInfo, GetDriveTypeW, GetFileInformationByHandle, GetFileType,
    SetFileInformationByHandle,
};

pub(super) struct Pins {
    handles: Vec<File>,
    bundle: Option<PathBuf>,
}

fn local(path: &Path) -> io::Result<()> {
    // Inspect the spelling before Path::ancestors can normalize separators or ".".
    let [drive, b':', b'\\', tail @ ..] = path.as_os_str().as_encoded_bytes() else {
        return Err(PermissionDenied.into());
    };
    if !drive.is_ascii_alphabetic()
        || tail.split(|&b| b == b'\\').any(|name| {
            name.is_empty()
                || name.ends_with(b".")
                || name.ends_with(b" ")
                || name.iter().any(|&b| b < 32 || b"/:*?\"<>|".contains(&b))
        })
    {
        return Err(PermissionDenied.into());
    }
    let root = [*drive as u16, b':' as u16, b'\\' as u16, 0];
    const DRIVE_FIXED: u32 = 3;
    // SAFETY: root is a terminated UTF-16 drive root.
    if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
        return Err(PermissionDenied.into());
    }
    Ok(())
}

fn open(
    path: &Path,
    directory: bool,
    delete: bool,
) -> io::Result<(File, BY_HANDLE_FILE_INFORMATION)> {
    // Use literal paths after validation so DOS device aliases cannot redirect an open.
    let mut name = OsString::from(r"\\?\");
    name.push(path);
    let file = File::options()
        .access_mode(FILE_READ_ATTRIBUTES | if delete { DELETE } else { 0 })
        .share_mode(if directory { FILE_SHARE_READ } else { 0 })
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(name)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file owns the live handle and info is writable for this call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the same open handle remains live through this check.
    if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK
        || info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DEVICE) != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory
    {
        return Err(PermissionDenied.into());
    }
    Ok((file, info))
}

impl Pins {
    pub(super) fn directories(path: &Path) -> io::Result<Self> {
        local(path)?;
        let mut handles = Vec::new();
        let ancestors: Vec<_> = path.ancestors().collect();
        for dir in ancestors.into_iter().rev().skip(1) {
            handles.push(open(dir, true, false)?.0);
        }
        Ok(Self {
            handles,
            bundle: None,
        })
    }

    // The caller holds the parent chain until this bundle is released.
    pub(super) fn bundle(path: &Path, expected_created: u64) -> io::Result<Self> {
        local(path)?;
        let (dir, info) = open(path, true, true)?;
        let time = info.ftCreationTime;
        if (u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime))
            != expected_created
        {
            return Err(PermissionDenied.into());
        }
        Ok(Self {
            handles: vec![dir],
            bundle: Some(path.to_owned()),
        })
    }

    pub(super) fn file(&mut self, path: &Path, expected_size: u64) -> io::Result<()> {
        // A failed validation permanently disarms deletion of this set.
        let bundle = self.bundle.take().ok_or(PermissionDenied)?;
        local(path)?;
        if path.parent() != Some(bundle.as_path()) {
            return Err(PermissionDenied.into());
        }
        let (file, info) = open(path, false, true)?;
        let size = u64::from(info.nFileSizeHigh) << 32 | u64::from(info.nFileSizeLow);
        if info.nNumberOfLinks != 1 || size != expected_size {
            return Err(PermissionDenied.into());
        }
        self.handles.push(file);
        self.bundle = Some(bundle);
        Ok(())
    }

    pub(super) fn delete(self) -> io::Result<()> {
        self.bundle.ok_or(PermissionDenied)?;
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        // Each child handle closes before the next iteration. The directory is last.
        for file in self.handles.into_iter().rev() {
            // SAFETY: both the validated handle and disposition live through the call.
            if unsafe {
                SetFileInformationByHandle(
                    file.as_raw_handle(),
                    FileDispositionInfo,
                    std::ptr::addr_of!(disposition).cast(),
                    size_of::<FILE_DISPOSITION_INFO>() as u32,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}
