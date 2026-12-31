//! Resolve paths only within the workspace or ordinary local data folders of
//! the interactive user. Pin each directory while inspecting or changing children.
use super::{Current, DENIED, INVALID, check};
use crate::user_context::folder;
use rd_controller::file_path_check;
use std::{
    fs::{self, File},
    io,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Globalization::CompareStringOrdinal,
    Storage::FileSystem::*,
    UI::Shell::{
        FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music,
        FOLDERID_Pictures, FOLDERID_Profile, FOLDERID_Videos,
    },
};

#[derive(Clone)]
pub(super) struct Locations {
    pub workspace: PathBuf,
    pub scratch: PathBuf,
    pub desktop: Option<PathBuf>,
    pub folders: Vec<PathBuf>,
}

fn local(path: &Path) -> bool {
    const DRIVE_FIXED: u32 = 3;
    let Some(s) = path.to_str() else { return false };
    if !path.is_absolute() || file_path_check(s, true).is_err() {
        return false;
    }
    let Some(drive) = path.ancestors().last() else {
        return false;
    };
    let root: Vec<_> = drive.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the absolute drive root is NUL-terminated.
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_FIXED }
}

impl Locations {
    pub fn new(root: &Path) -> io::Result<Self> {
        if !local(root) {
            return Err(DENIED.into());
        }
        let profile = folder(&FOLDERID_Profile)?;
        let safe = |p: &PathBuf| {
            p.strip_prefix(&profile).is_ok_and(|suffix| {
                suffix.components().next().is_some_and(|c| {
                    let name = c.as_os_str().to_string_lossy();
                    !name.starts_with('.') && !name.eq_ignore_ascii_case("AppData")
                })
            }) && !p.starts_with(root)
                && !root.starts_with(p)
                && local(p)
        };
        let desktop = folder(&FOLDERID_Desktop).ok().filter(safe);
        let folders = [
            FOLDERID_Documents,
            FOLDERID_Downloads,
            FOLDERID_Pictures,
            FOLDERID_Music,
            FOLDERID_Videos,
        ]
        .iter()
        .filter_map(|id| folder(id).ok())
        .filter(safe)
        .chain(desktop.clone())
        .collect();
        Ok(Self {
            workspace: root.join("workspace"),
            scratch: root.join("transfers"),
            desktop,
            folders,
        })
    }

    pub fn resolve(&self, value: &str, listing: bool) -> io::Result<PathBuf> {
        file_path_check(value, listing)?;
        let path: PathBuf = self.workspace.join(value).components().collect();
        if !path.starts_with(&self.workspace)
            && !self.folders.iter().any(|base| path.starts_with(base))
        {
            return Err(DENIED.into());
        }
        // Validate the joined path as well, including the total UTF-16 length.
        file_path_check(path.to_str().ok_or(INVALID)?, listing)?;
        Ok(path)
    }
}

// A long path spelling must match the opened object. In particular, do not
// accept alternate short names or an ancestor swapped for a junction.
fn matches_path(file: &File, path: &Path) -> bool {
    let expected: Vec<_> = r"\\?\"
        .encode_utf16()
        .chain(path.as_os_str().encode_wide())
        .collect();
    let mut actual = vec![0u16; expected.len() + 1];
    // SAFETY: both slices have the lengths supplied and the handle is live.
    unsafe {
        let n = GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            actual.as_mut_ptr(),
            actual.len() as u32,
            0,
        );
        n as usize == expected.len()
            && CompareStringOrdinal(actual.as_ptr(), n as i32, expected.as_ptr(), n as i32, 1) == 2
    }
}

pub(super) fn open(path: &Path, read: bool) -> io::Result<File> {
    let mut options = File::options();
    if read {
        options.read(true).share_mode(FILE_SHARE_READ);
    } else {
        options
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    let file = options
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file is live and info is an initialized output buffer.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 && info.nNumberOfLinks != 1)
        || !matches_path(&file, path)
    {
        return Err(DENIED.into());
    }
    Ok(file)
}

pub(super) fn pin(path: &Path, create: bool, current: Current<'_>) -> io::Result<Vec<File>> {
    let mut held = Vec::new();
    let chain: Vec<_> = path.ancestors().collect();
    if !path.is_absolute() || chain.len() > 512 {
        return Err(INVALID.into());
    }
    for part in chain.into_iter().rev() {
        check(current)?;
        let handle = match open(part, false) {
            Ok(handle) => handle,
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                check(current)?;
                match fs::create_dir(part) {
                    Ok(()) => (),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                    Err(e) => return Err(e),
                }
                open(part, false)?
            }
            Err(e) => return Err(e),
        };
        if !handle.metadata()?.is_dir() {
            return Err(INVALID.into());
        }
        held.push(handle);
    }
    Ok(held)
}

pub(super) fn preflight(path: &Path, directory: bool, current: Current<'_>) -> io::Result<bool> {
    let inspect = || -> io::Result<bool> {
        let _held = pin(path.parent().ok_or(INVALID)?, false, current)?;
        let item = open(path, false)?;
        if item.metadata()?.is_dir() != directory {
            return Err(INVALID.into());
        }
        Ok(true)
    };
    match inspect() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        result => result,
    }
}
