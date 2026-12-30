//! Post-commit single-file extraction cleanup for the installed support host.
mod pins;
mod registry;
#[cfg(test)]
mod tests;

use pins::Pins;
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs,
    io::{self, ErrorKind::InvalidData},
    os::windows::{ffi::OsStringExt, fs::MetadataExt},
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
    System::SystemInformation::GetSystemWindowsDirectoryW,
};

const SERVICE: &str = "RemoteDebugger.Support";
// The current host can omit FFmpeg. Older extractions may still contain these DLLs.
const LIBRARIES: [(&str, Option<u64>); 12] = [
    ("avcodec-63.dll", Some(118445056)),
    ("avdevice-63.dll", Some(4048384)),
    ("avfilter-12.dll", Some(36683264)),
    ("avformat-63.dll", Some(23643648)),
    ("avutil-61.dll", Some(3030528)),
    ("swresample-7.dll", Some(738816)),
    ("swscale-10.dll", Some(2370048)),
    ("D3DCompiler_47_cor3.dll", None),
    ("PenImc_cor3.dll", None),
    ("PresentationNative_cor3.dll", None),
    ("vcruntime140_cor3.dll", None),
    ("wpfgfx_cor3.dll", None),
];

#[derive(Default, Deserialize, Serialize, Debug, PartialEq)]
struct Sweep {
    removed: u64,
    bytes: u64,
    remaining: u64,
}

#[derive(Deserialize, Serialize)]
struct Bundle {
    sha256: String,
    name: String,
    previous: Option<String>,
    system: Sweep,
    users: Sweep,
}

fn bundle_id(name: &str) -> bool {
    name.len() == 32
        && name.ends_with('=')
        && name
            .bytes()
            .take(31)
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'+'))
}

fn rollback(json: Option<&str>, active: &str) -> io::Result<Option<String>> {
    let Some(json) = json else { return Ok(None) };
    let old: Bundle = serde_json::from_str(json)?;
    let previous = if old.name == active {
        old.previous
    } else {
        Some(old.name)
    };
    if previous.as_deref().is_some_and(|id| !bundle_id(id)) {
        return Err(InvalidData.into());
    }
    Ok(previous)
}

struct Active<'a> {
    _chain: Pins,
    name: &'a str,
    created: u64,
    sizes: HashMap<&'static str, u64>,
}

impl<'a> Active<'a> {
    fn open(temp: &Path, name: &'a str) -> io::Result<Self> {
        if !bundle_id(name) {
            return Err(InvalidData.into());
        }
        let path = temp.join(".net").join(SERVICE).join(name);
        let chain = Pins::directories(&path)?;
        let created = fs::symlink_metadata(&path)?.creation_time();
        let mut sizes = HashMap::new();
        for (dll, fallback) in LIBRARIES {
            let size = match fs::symlink_metadata(path.join(dll)) {
                Ok(m) if m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 => {
                    m.len()
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => fallback.ok_or(e)?,
                _ => return Err(InvalidData.into()),
            };
            sizes.insert(dll, size);
        }
        Ok(Self {
            _chain: chain,
            name,
            created,
            sizes,
        })
    }

    fn remove(&self, path: &Path, created: u64) -> io::Result<u64> {
        let mut pins = Pins::bundle(path, created)?;
        let mut bytes = 0u64;
        for (i, entry) in fs::read_dir(path)?.enumerate() {
            if i >= self.sizes.len() {
                return Err(InvalidData.into());
            }
            let entry = entry?;
            let name = entry.file_name();
            let size = *self
                .sizes
                .get(name.to_str().ok_or(InvalidData)?)
                .ok_or(InvalidData)?;
            pins.file(&entry.path(), size)?;
            bytes = bytes.checked_add(size).ok_or(InvalidData)?;
        }
        pins.delete()?;
        Ok(bytes)
    }

    fn prune(&self, cache: &Path, previous: Option<&str>) -> io::Result<Sweep> {
        let _chain = Pins::directories(cache)?;
        let mut dirs = Vec::new();
        for entry in fs::read_dir(cache)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !bundle_id(&name) {
                continue;
            }
            let meta = entry.metadata()?;
            if meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
                dirs.push((name, meta.creation_time()));
            }
        }
        let mut sweep = Sweep {
            remaining: dirs.len() as u64,
            ..Sweep::default()
        };
        // A sibling cache can have extracted this release at a different time.
        let cutoff = dirs
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(self.name))
            .map_or(self.created, |(_, created)| *created);
        dirs.retain(|(name, created)| !name.eq_ignore_ascii_case(self.name) && *created < cutoff);
        dirs.sort_by_key(|(_, created)| Reverse(*created));
        // Preserve the recorded rollback, or the newest older copy on first use.
        let keep = dirs
            .iter()
            .position(|(name, _)| Some(name.as_str()) == previous)
            .unwrap_or(0);
        for (i, (name, created)) in dirs.into_iter().enumerate() {
            if i != keep
                && let Ok(bytes) = self.remove(&cache.join(name), created)
            {
                sweep.removed += 1;
                sweep.bytes += bytes;
                sweep.remaining -= 1;
            }
        }
        Ok(sweep)
    }

    fn sweep(&self, temps: &[PathBuf], previous: Option<&str>) -> Sweep {
        let mut seen = HashSet::new();
        let mut total = Sweep::default();
        for temp in temps {
            if !seen.insert(temp.as_os_str().to_string_lossy().to_uppercase()) {
                continue;
            }
            for product in ["RemoteDebugger", SERVICE] {
                if let Ok(sweep) = self.prune(&temp.join(".net").join(product), previous) {
                    total.removed += sweep.removed;
                    total.bytes += sweep.bytes;
                    total.remaining += sweep.remaining;
                }
            }
        }
        total
    }
}

fn after_commit(temp: usize, name: &str, hash: &str) -> io::Result<()> {
    if !bundle_id(name) || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(InvalidData.into());
    }
    let mut buffer = [0u16; 261];
    // SAFETY: the OS writes at most buffer.len() wide characters.
    let len =
        unsafe { GetSystemWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 || len >= buffer.len() {
        return Err(InvalidData.into());
    }
    let windows = PathBuf::from(OsString::from_wide(&buffer[..len]));
    let temps = [windows.join("SystemTemp"), windows.join("Temp")];
    let active = Active::open(temps.get(temp).ok_or(InvalidData)?, name)?;
    let previous = rollback(registry::read()?.as_deref(), name)?;
    let profiles = registry::profile_temps()?;
    // Persist only bundle identity and aggregate counts, never profile names or paths.
    let summary = Bundle {
        sha256: hash.into(),
        name: name.into(),
        system: active.sweep(&temps, previous.as_deref()),
        users: active.sweep(&profiles, previous.as_deref()),
        previous,
    };
    registry::write(&serde_json::to_string(&summary)?)
}

/// # Safety
/// The verified host must provide both byte buffers for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_runtime_cache_after_commit(
    temp: u32,
    name: *const u8,
    name_len: u32,
    hash: *const u8,
    hash_len: u32,
) -> i32 {
    if temp > 1 || name.is_null() || hash.is_null() || name_len != 32 || hash_len != 64 {
        return 0;
    }
    // SAFETY: the host provides the lengths above and owns both buffers until return.
    let (name, hash) = unsafe {
        (
            std::slice::from_raw_parts(name, 32),
            std::slice::from_raw_parts(hash, 64),
        )
    };
    let (Ok(name), Ok(hash)) = (str::from_utf8(name), str::from_utf8(hash)) else {
        return 0;
    };
    i32::from(after_commit(temp as usize, name, hash).is_ok())
}
