//! Windows file-drop operations for already authorized, resolved paths.
//! The caller owns consent, workspace boundaries and request cancellation.
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::Path,
};
use windows_sys::Win32::{
    Globalization::CompareStringOrdinal,
    Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT},
};

const LIMIT: i32 = 10_000;
const INVALID: i32 = 87;
const CANCELLED: i32 = 1223;
const REPARSE: i32 = -1;
const TOO_MANY: i32 = -2;
const MISMATCH: i32 = -3;
const CONFLICT: i32 = -4;
type Visit = extern "system" fn(*const u16, i32, *const u16, i32, i32, u64, u64) -> i32;
type Cancelled = extern "system" fn() -> i32;

fn code(error: io::Error) -> i32 {
    error.raw_os_error().unwrap_or(INVALID)
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().collect()
}

fn valid_name(name: &[u16]) -> bool {
    String::from_utf16(name).is_ok_and(|s| rd_controller::valid_transfer_name(&s))
}

/// # Safety
/// UTF-16 data is borrowed only for this call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_drop_name(data: *const u16, len: i32) -> i32 {
    if data.is_null() || !(1..=259).contains(&len) {
        return INVALID;
    }
    if valid_name(unsafe { std::slice::from_raw_parts(data, len as usize) }) {
        0
    } else {
        INVALID
    }
}

/// # Safety
/// The caller lends one complete UTF-8 manifest for the synchronous check.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_drop_validate(data: *const u8, len: usize) -> i32 {
    let Some(bytes) = (unsafe { crate::identity::bytes(data, len) }) else {
        return INVALID;
    };
    match serde_json::from_slice::<Vec<serde_json::Value>>(bytes) {
        Ok(items) if rd_controller::validate_transfer_entries(&items).is_ok() => 0,
        _ => INVALID,
    }
}

// The host pins a single path only for the synchronous call.
unsafe fn path_arg(data: *const u16, len: i32) -> Result<OsString, i32> {
    if data.is_null() || !(1..=32767).contains(&len) {
        return Err(INVALID);
    }
    let raw = unsafe { std::slice::from_raw_parts(data, len as usize) };
    if raw.contains(&0) {
        return Err(INVALID);
    }
    let text = OsString::from_wide(raw);
    if !Path::new(&text).is_absolute() {
        return Err(INVALID);
    }
    Ok(text)
}

struct Manifest {
    remaining: i32,
    visit: Visit,
    cancelled: Cancelled,
}

impl Manifest {
    fn emit(&self, path: &Path, name: &[u16], info: &fs::Metadata) -> Result<(), i32> {
        let full = wide(path.as_os_str());
        let dir = info.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0;
        if (self.visit)(
            full.as_ptr(),
            full.len() as i32,
            name.as_ptr(),
            name.len() as i32,
            i32::from(dir),
            if dir { 0 } else { info.file_size() },
            info.last_write_time(),
        ) != 0
        {
            return Err(CANCELLED);
        }
        Ok(())
    }

    fn list(&self, directory: &Path) -> Result<(), i32> {
        for item in fs::read_dir(directory).map_err(code)?.take(1000) {
            if (self.cancelled)() != 0 {
                return Err(CANCELLED);
            }
            let entry = item.map_err(code)?;
            self.emit(
                &entry.path(),
                &wide(&entry.file_name()),
                &entry.metadata().map_err(code)?,
            )?;
        }
        Ok(())
    }

    fn walk(&mut self, path: &Path, relative: &Path) -> Result<(), i32> {
        if (self.cancelled)() != 0 {
            return Err(CANCELLED);
        }
        if self.remaining <= 0 {
            return Err(TOO_MANY);
        }
        let name = wide(relative.as_os_str());
        if !(1..=259).contains(&name.len()) || !valid_name(&name) {
            return Err(INVALID);
        }
        let info = fs::symlink_metadata(path).map_err(code)?;
        if info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(REPARSE);
        }
        // The visitor rejects duplicate relative names before descent.
        self.emit(path, &name, &info)?;
        self.remaining -= 1;
        if info.is_dir() {
            let mut children = Vec::new();
            for entry in fs::read_dir(path).map_err(code)? {
                if (self.cancelled)() != 0 {
                    return Err(CANCELLED);
                }
                if children.len() >= self.remaining as usize {
                    return Err(TOO_MANY);
                }
                children.push(wide(&entry.map_err(code)?.file_name()));
            }
            children.sort_by(|a, b| {
                let order = unsafe {
                    CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1)
                };
                order.cmp(&2)
            });
            for child in children {
                let child = OsString::from_wide(&child);
                self.walk(&path.join(&child), &relative.join(&child))?;
            }
        }
        Ok(())
    }
}

/// # Safety
/// The host lends a UTF-16 path and synchronous, non-throwing callbacks.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_drop_manifest(
    data: *const u16,
    len: i32,
    remaining: i32,
    visit: Visit,
    cancelled: Cancelled,
) -> i32 {
    if !(1..=LIMIT).contains(&remaining) {
        return TOO_MANY;
    }
    let source = match unsafe { path_arg(data, len) } {
        Ok(s) => s,
        Err(e) => return e,
    };
    let path = Path::new(&source);
    let mut manifest = Manifest {
        remaining,
        visit,
        cancelled,
    };
    match path.file_name() {
        Some(name) => manifest.walk(path, Path::new(name)).err().unwrap_or(0),
        None => INVALID,
    }
}

/// # Safety
/// Same borrowing contract as rd_drop_manifest. No recursion on a folder listing.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_drop_list(
    data: *const u16,
    len: i32,
    visit: Visit,
    cancelled: Cancelled,
) -> i32 {
    let list = Manifest {
        remaining: 0,
        visit,
        cancelled,
    };
    unsafe { path_arg(data, len) }
        .and_then(|path| list.list(Path::new(&path)))
        .err()
        .unwrap_or(0)
}

// Never traverse an existing link, including a dangling junction that an
// existence check alone might have missed. The host checks containment first.
fn destination(path: &Path, directory: bool, create: bool) -> Result<i32, i32> {
    let mut existing = None;
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(m) if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => {
                return Err(REPARSE);
            }
            Ok(m) if ancestor == path => existing = Some(m.is_dir()),
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(code(e)),
        }
    }
    match existing {
        Some(dir) if dir != directory => Err(MISMATCH),
        Some(false) => Ok(CONFLICT),
        None if create && directory => fs::create_dir_all(path).map(|_| 0).map_err(code),
        _ => Ok(0),
    }
}

/// # Safety
/// The resolved destination is borrowed for this call. No overwrite or file
/// creation is performed here. Only the explicit create-directories RPC writes.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_drop_destination(
    data: *const u16,
    len: i32,
    directory: i32,
    create: i32,
) -> i32 {
    let result = unsafe { path_arg(data, len) }
        .and_then(|path| destination(Path::new(&path), directory == 1, create == 1));
    result.unwrap_or_else(|e| e)
}

/// # Safety
/// The host validates a relative path, then lends its UTF-16 code units and
/// a disjoint 592-byte FILEDESCRIPTORW in the outgoing group.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_drop_descriptor(
    name: *const u16,
    len: i32,
    dir: i32,
    size: i64,
    modified: i64,
    out: &mut [u8; 592],
) -> i32 {
    if name.is_null()
        || !(1..=259).contains(&len)
        || size < 0
        || modified < 0
        || !matches!(dir, 0 | 1)
    {
        return INVALID;
    }
    let name = unsafe { std::slice::from_raw_parts(name, len as usize) };
    if !valid_name(name) {
        return INVALID;
    }
    out.fill(0);
    out[..4].copy_from_slice(
        &(if dir == 1 {
            0x80004024u32
        } else {
            0x80004064u32
        })
        .to_le_bytes(),
    );
    out[36] = if dir == 1 { 16 } else { 128 };
    out[56..64].copy_from_slice(&modified.to_le_bytes());
    out[64..68].copy_from_slice(&((size >> 32) as u32).to_le_bytes());
    out[68..72].copy_from_slice(&(size as u32).to_le_bytes());
    for (pair, unit) in out[72..].as_chunks_mut::<2>().0.iter_mut().zip(name) {
        let c = if *unit == 47 { 92 } else { *unit };
        pair.copy_from_slice(&c.to_le_bytes());
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_virtual_file_has_split_size_and_no_stale_bytes() {
        let name = wide(OsStr::new("folder/café.bin"));
        let mut out = [255; 592];
        assert_eq!(
            unsafe {
                rd_drop_descriptor(name.as_ptr(), name.len() as i32, 0, 5 << 30, 731, &mut out)
            },
            0
        );
        assert_eq!(&out[64..72], &[1, 0, 0, 0, 0, 0, 0, 64]);
        assert_eq!(out[84], 92);
        assert_eq!(out[92], 233);
        assert!(out[72 + name.len() * 2..].iter().all(|n| *n == 0));
    }
}
