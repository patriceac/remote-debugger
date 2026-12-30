//! Shared file operations for the fixed updater and installed service.
use crate::{checked, require, wide};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::*;

pub fn update_lock(product: &Path) -> io::Result<File> {
    let path = product.join("support-update.lock");
    safe(&path)?;
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

pub fn safe(path: &Path) -> io::Result<()> {
    require(path.is_absolute() && !path.components().any(|c| matches!(c, Component::ParentDir)))?;
    for component in path.ancestors() {
        match fs::symlink_metadata(component) {
            Ok(m) => {
                if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub fn suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut raw = path.as_os_str().to_owned();
    raw.push(suffix);
    raw.into()
}

pub fn read(path: &Path, max: usize) -> io::Result<Vec<u8>> {
    safe(path)?;
    let mut file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    require(
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            && meta.is_file()
            && meta.len() <= max as u64,
    )?;
    let mut bytes = vec![0; meta.len() as usize];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> io::Result<T> {
    serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub fn remove(path: &Path) -> io::Result<()> {
    safe(path)?;
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

pub fn replace(src: &Path, dest: &Path) -> io::Result<()> {
    safe(src)?;
    safe(dest)?;
    unsafe {
        checked(MoveFileExW(
            wide(src).as_ptr(),
            wide(dest).as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        ))
    }
}

pub fn create(path: &Path) -> io::Result<File> {
    // Create a fresh file with its own inherited DACL. Never truncate a file
    // through an old hard link, even when replacing a stale staging artifact.
    remove(path)?;
    File::options()
        .write(true)
        .share_mode(0)
        .create_new(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

pub fn save(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = suffix(path, &format!(".{}.new", std::process::id()));
    let mut file = create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    replace(&tmp, path)
}

pub fn write(path: &Path, value: &impl Serialize) -> io::Result<()> {
    save(path, &serde_json::to_vec(value)?)
}
