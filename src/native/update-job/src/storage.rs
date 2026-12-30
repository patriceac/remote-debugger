//! Paths are derived from Windows known folders. Neither the relay nor a
//! journal can select a destination, command path, backup root or filename.
use crate::require;
pub use rd_update_job::durable::{
    create, decode, read, remove, replace, safe, save, suffix, write,
};
use rd_update_job::{digest, digest_id, pin_file, version};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
#[cfg(test)]
use std::fs;
use std::{
    ffi::OsString,
    fs::File,
    io,
    os::windows::{ffi::OsStringExt, io::AsRawHandle},
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Storage::FileSystem::*,
    UI::Shell::{CSIDL_COMMON_APPDATA, CSIDL_PROGRAM_FILES, SHGetFolderPathW},
};

pub struct Paths {
    pub product: PathBuf,
    pub install: PathBuf,
    pub data: PathBuf,
    pub support: PathBuf,
    pub state: PathBuf,
    pub targets: [PathBuf; 4],
}

fn folder(id: u32) -> io::Result<PathBuf> {
    let mut buffer = [0; 260];
    let result =
        unsafe { SHGetFolderPathW(null_mut(), id as i32, null_mut(), 0, buffer.as_mut_ptr()) };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result));
    }
    let end = buffer
        .iter()
        .position(|v| *v == 0)
        .ok_or(io::ErrorKind::InvalidData)?;
    Ok(PathBuf::from(OsString::from_wide(&buffer[..end])))
}

impl Paths {
    pub fn installed() -> io::Result<Self> {
        let paths = Self::new(folder(CSIDL_PROGRAM_FILES)?, folder(CSIDL_COMMON_APPDATA)?);
        require(
            std::env::current_exe()?.as_os_str().eq_ignore_ascii_case(
                paths
                    .install
                    .join("RemoteDebugger.UpdateJob.exe")
                    .as_os_str(),
            ),
        )?;
        paths.validate()?;
        Ok(paths)
    }
    fn new(program: PathBuf, machine: PathBuf) -> Self {
        let product = program.join("RemoteDebugger");
        let install = product.join("Updater");
        let data = install.join("Private");
        let support = product.join("Support");
        let state = machine.join(r"RemoteDebugger\Support");
        let targets = [
            product.join("RemoteDebugger.exe"),
            support.join("RemoteDebugger.Support.exe"),
            state.join("platform.json"),
            product.join("build-info.json"),
        ];
        Self {
            product,
            install,
            data,
            support,
            state,
            targets,
        }
    }
    pub fn app(&self) -> &Path {
        &self.targets[0]
    }
    pub fn broker(&self) -> &Path {
        &self.targets[1]
    }
    pub fn config(&self) -> &Path {
        &self.targets[2]
    }
    pub fn cache(&self) -> PathBuf {
        self.support.join("verified-images.txt")
    }
    pub fn transactions(&self) -> PathBuf {
        self.state.join("transactions")
    }
    pub fn validate(&self) -> io::Result<()> {
        safe(&self.data)?;
        require(self.data.is_dir())?;
        for file in &self.targets {
            safe(file)?;
        }
        Ok(())
    }
    pub fn lock(&self) -> io::Result<File> {
        self.validate()?;
        rd_update_job::durable::update_lock(&self.product)
    }
    pub fn enrolled(&self) -> io::Result<String> {
        let bytes = read(&self.install.join("enrolled.txt"), 64)?;
        let value = String::from_utf8(bytes).map_err(|_| io::ErrorKind::InvalidData)?;
        require(digest_id(&value))?;
        Ok(value)
    }

    pub fn allowed(&self, fingerprint: &str) -> io::Result<bool> {
        let enrolled = self.install.join("enrolled.txt");
        Ok(!self.install.join("removing").try_exists()?
            && enrolled.try_exists()?
            && self.enrolled()? == fingerprint)
    }

    pub fn baseline(&self) -> io::Result<Release> {
        let seed: Release = json(&self.data.join("baseline.json"))?;
        seed.validate()?;
        Ok(seed)
    }
}

pub fn json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    decode(&read(path, 16 * 1024 * 1024)?)
}

pub fn optional<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    if path.try_exists()? {
        json(path).map(Some)
    } else {
        Ok(None)
    }
}

pub fn hash(path: &Path) -> io::Result<String> {
    safe(path)?;
    digest(pin_file(path)?)
}

pub fn copy(src: &Path, dest: &Path) -> io::Result<()> {
    safe(src)?;
    let mut input = pin_file(src)?;
    let mut output = create(dest)?;
    io::copy(&mut input, &mut output)?;
    output.sync_all()
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub sha256: String,
}
impl Release {
    pub fn validate(&self) -> io::Result<()> {
        version(&self.version)?;
        require(digest_id(&self.sha256))
    }
    pub fn forward_or_same(&self, old: &Self) -> io::Result<()> {
        old.validate()?;
        self.validate()?;
        let order = version(&self.version)?.cmp(&version(&old.version)?);
        require(order.is_gt() || (order.is_eq() && self.sha256 == old.sha256))
    }
}

/// Match the Windows FILE_ID_INFO + .NET Guid:N + basic info combination
/// used by the desktop and broker. Unsupported volumes miss the cache.
pub fn stamp(file: &File) -> Option<String> {
    let mut basic = FILE_BASIC_INFO::default();
    let mut id = FILE_ID_INFO::default();
    unsafe {
        if GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw mut basic).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        ) == 0
            || GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileIdInfo,
                (&raw mut id).cast(),
                size_of::<FILE_ID_INFO>() as u32,
            ) == 0
            || basic.ChangeTime == 0
            || id.FileId.Identifier == [0; 16]
        {
            return None;
        }
    }
    let mut guid = id.FileId.Identifier;
    guid[..4].reverse();
    guid[4..6].reverse();
    guid[6..8].reverse();
    Some(format!(
        "{:016X}{:032x}{:016X}{:016X}{:016X}",
        id.VolumeSerialNumber,
        u128::from_be_bytes(guid),
        file.metadata().ok()?.len(),
        basic.LastWriteTime,
        basic.ChangeTime
    ))
}

#[derive(Debug, PartialEq)]
pub struct Cache {
    pub release: Release,
    pub stamps: [String; 2],
}

impl Cache {
    pub fn load(paths: &Paths, pin: &str) -> Option<Self> {
        let data = String::from_utf8(read(&paths.cache(), 512).ok()?).ok()?;
        let [ver, hash, publisher, app, svc]: [&str; 5] = data
            .trim_start_matches('\u{feff}')
            .lines()
            .collect::<Vec<_>>()
            .try_into()
            .ok()?;
        if publisher != pin
            || ![app, svc]
                .iter()
                .all(|s| s.len() == 96 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return None;
        }
        let release = Release {
            version: ver.to_owned(),
            sha256: hash.to_owned(),
        };
        release.validate().ok()?;
        Some(Self {
            release,
            stamps: [app.to_owned(), svc.to_owned()],
        })
    }
    pub fn save(paths: &Paths, pin: &str, release: &Release, stamps: [Option<String>; 2]) {
        let [Some(a), Some(b)] = stamps else {
            return;
        };
        let data = format!(
            "{}\r\n{}\r\n{pin}\r\n{a}\r\n{b}\r\n",
            release.version, release.sha256
        );
        // Missing the performance cache is safe. A later check re-hashes.
        let _ = save(&paths.cache(), data.as_bytes());
    }
}

#[cfg(test)]
pub struct Fixture {
    root: PathBuf,
    pub paths: Paths,
}
#[cfg(test)]
impl Fixture {
    pub fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("update-job-test-{}-{id}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let paths = Paths::new(root.join("Program"), root.join("Data"));
        for dir in [&paths.data, &paths.support, &paths.state] {
            fs::create_dir_all(dir).unwrap();
        }
        Self { root, paths }
    }
}
#[cfg(test)]
impl Drop for Fixture {
    fn drop(&mut self) {
        if self.root.parent()
            == std::env::current_exe()
                .ok()
                .as_deref()
                .and_then(Path::parent)
            && self
                .root
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("update-job-test-")
        {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}
