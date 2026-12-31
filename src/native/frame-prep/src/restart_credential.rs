//! Current-user storage for the interactive controller. The first byte is a
//! display hint only. The protected copy must agree before the host may use it.
use crate::identity::{Emit, bytes};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    slice,
};
use tempfile::NamedTempFile;
use zeroize::Zeroizing;

const MAX_FILE: usize = 64 * 1024;
const INVALID: i32 = -3;

fn save(path: &Path, binding: &[u8], value: &[u16], pin: bool) -> io::Result<()> {
    // Reserve the entire UTF-8 upper bound so reallocations never copy the secret.
    let mut plain = Zeroizing::new(Vec::with_capacity(1 + 3 * value.len()));
    plain.push(u8::from(pin));
    for c in char::decode_utf16(value.iter().copied()) {
        let c = c.unwrap_or(char::REPLACEMENT_CHARACTER);
        if c.is_control() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut buf = Zeroizing::new([0u8; 4]);
        plain.extend_from_slice(c.encode_utf8(buf.as_mut_slice()).as_bytes());
    }
    let sealed = rd_controller::protect_data(&plain, binding, true, false)?;
    drop(plain);
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(directory)?;
    let mut temp = NamedTempFile::new_in(directory)?;
    temp.write_all(&[u8::from(pin)])?;
    temp.write_all(&sealed)?;
    temp.persist(path)?;
    Ok(())
}

fn open(path: &Path, binding: &[u8], emit: Emit) -> Option<i32> {
    let mut record = Vec::new();
    File::open(path)
        .ok()?
        .take((MAX_FILE + 1) as u64)
        .read_to_end(&mut record)
        .ok()?;
    if !(2..=MAX_FILE).contains(&record.len()) || record[0] > 1 {
        return None;
    }
    let plain = rd_controller::protect_data(&record[1..], binding, false, false).ok()?;
    if plain.len() < 2 || plain[0] != record[0] {
        return None;
    }
    Some(emit(plain.as_ptr(), plain.len()))
}

/// # Safety
/// The controller borrows the root, binding context and optional UTF-16 value
/// for one synchronous call. The open callback must copy before returning.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_restart_credential(
    action: i32,
    root: *const u16,
    root_len: i32,
    context: *const u8,
    context_len: usize,
    value: *const u16,
    len: i32,
    emit: Option<Emit>,
) -> i32 {
    if root.is_null() || !(1..=32767).contains(&root_len) || !(1..=1024).contains(&context_len) {
        return 0;
    }
    let Some(scope) = (unsafe { bytes(context, context_len) }) else {
        return 0;
    };
    let root = PathBuf::from(OsString::from_wide(unsafe {
        slice::from_raw_parts(root, root_len as usize)
    }));
    if !root.is_absolute() || !scope.starts_with(b"RemoteDebugger/Restart/v1/") {
        return 0;
    }
    let binding = Sha256::digest(scope);
    let path = root
        .join("restart-credentials")
        .join(format!("{binding:X}.dpapi"));
    match action {
        0 => i32::from(path.is_file()),
        1 => {
            let mut hint = [0];
            match File::open(path).and_then(|mut file| file.read_exact(&mut hint)) {
                Ok(()) if hint[0] <= 1 => i32::from(hint[0]) + 1,
                _ => 0,
            }
        }
        2 => match fs::remove_file(path) {
            Ok(()) => 1,
            Err(e) => i32::from(e.kind() == io::ErrorKind::NotFound),
        },
        3 | 4 => {
            if value.is_null() || !(1..=512).contains(&len) {
                return INVALID;
            }
            let text = unsafe { slice::from_raw_parts(value, len as usize) };
            match save(&path, &binding, text, action == 4) {
                Ok(()) => 1,
                Err(e) if e.kind() == io::ErrorKind::InvalidInput => INVALID,
                Err(_) => 0,
            }
        }
        5 => emit
            .and_then(|copy| open(&path, &binding, copy))
            .unwrap_or(0),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_hint_and_account_binding_must_match_the_protected_record() {
        extern "system" fn accepted(_: *const u8, _: usize) -> i32 {
            1
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.dpapi");
        let data = "sample".encode_utf16().collect::<Vec<_>>();
        save(&file, &[1; 32], &data, true).unwrap();
        assert_eq!(open(&file, &[1; 32], accepted), Some(1));
        assert_eq!(open(&file, &[2; 32], accepted), None);
        let mut record = fs::read(&file).unwrap();
        record[0] = 0;
        fs::write(&file, record).unwrap();
        assert_eq!(open(&file, &[1; 32], accepted), None);
    }
}
