//! The catalog UI and maintenance client review local files or exact WinGet
//! releases. Only the download operation owns a directory to clean up.
#[path = "../../desktop-cli/src/winget.rs"]
mod winget;

use crate::{installer, maintenance_client};
use rd_controller::catalog::{self, Entry, label};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    ffi::c_void,
    fs::{self, File},
    io,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::PathBuf,
    slice,
};
use tempfile::TempDir;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_SHARE_WRITE,
};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    Search {
        query: String,
    },
    Inspect {
        file: String,
    },
    Download {
        id: String,
        version: String,
    },
    List {
        root: PathBuf,
    },
    Remove {
        root: PathBuf,
        id: String,
    },
    Add {
        root: PathBuf,
    },
    Command(Command),
    Jobs {
        root: PathBuf,
        job: maintenance_client::Request,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Command {
    root: PathBuf,
    verb: String,
    query: String,
    file: String,
    winget_id: String,
    version: String,
    id: String,
}

// Keep the directory open against replacement during download and review.
// Drop the handle before TempDir removes its own files.
struct Download {
    _held: File,
    dir: TempDir,
}

impl Download {
    fn new() -> io::Result<Self> {
        let dir = tempfile::Builder::new().prefix("rd-winget-").tempdir()?;
        let held = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(dir.path())?;
        let metadata = held.metadata()?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self { _held: held, dir })
    }

    fn installer(&self) -> io::Result<PathBuf> {
        let invalid = || io::Error::other("Select a single supported per-user installer.");
        let mut selected = None;
        for item in fs::read_dir(self.dir.path())? {
            let item = item?;
            let path = item.path();
            if !path.extension().is_some_and(|ext| {
                ["exe", "msi", "msix"]
                    .iter()
                    .any(|kind| ext.eq_ignore_ascii_case(kind))
            }) {
                continue;
            }
            if !item.file_type()?.is_file() || selected.is_some() {
                return Err(invalid());
            }
            selected = Some(path);
        }
        selected.ok_or_else(invalid)
    }
}

fn offline_hash(info: &str) -> io::Result<String> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "This version has no verifiable offline installer for the current user.",
        )
    };
    let mut hash = None;
    for line in info.split(['\r', '\n']) {
        let Some((field, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if field
            .trim()
            .eq_ignore_ascii_case("Offline Distribution Supported")
            && value
                .get(..5)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("false"))
        {
            return Err(invalid());
        }
        if field.trim().eq_ignore_ascii_case("Installer SHA256") {
            if hash.is_some() || value.len() != 64 || !value.bytes().all(|c| c.is_ascii_hexdigit())
            {
                return Err(invalid());
            }
            hash = Some(value.to_ascii_uppercase());
        }
    }
    hash.ok_or_else(invalid)
}

fn download(
    id: &str,
    version: &str,
    mut run: impl FnMut(&[&str]) -> io::Result<String>,
) -> io::Result<(Download, String)> {
    if !label(id, 128) || !label(version, 48) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Select an exact package and version.",
        ));
    }
    let mut args = vec![
        "show",
        "--id",
        id,
        "--exact",
        "--version",
        version,
        "--scope",
        "user",
        "--architecture",
        "x64",
    ];
    let expected = offline_hash(&run(&args)?)?;
    let folder = Download::new()?;
    let path = folder
        .dir
        .path()
        .to_str()
        .ok_or(io::ErrorKind::InvalidData)?;
    args[0] = "download";
    args.extend(["--skip-dependencies", "--download-directory", path]);
    run(&args)?;
    Ok((folder, expected))
}

// The desktop gets a read-only view of the metadata. Only this native review
// can be submitted for signing, and its download stays pinned until release.
struct Candidate {
    file: PathBuf,
    entry: Entry,
    _download: Option<Download>,
}

impl Candidate {
    fn view(&self) -> io::Result<Value> {
        let file = self.file.to_str().ok_or(io::ErrorKind::InvalidData)?;
        Ok(json!({"entry":self.entry,"fileName":file}))
    }

    fn local(file: String) -> io::Result<Self> {
        if file.is_empty() || file.contains('\0') {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let file = std::path::absolute(file)?;
        let entry = installer::candidate(&file, None)?;
        Ok(Self {
            file,
            entry,
            _download: None,
        })
    }

    fn winget(id: &str, version: &str, cancelled: &dyn Fn() -> bool) -> io::Result<Self> {
        let (folder, hash) = download(id, version, |args| winget::run(args, cancelled))?;
        let file = folder.installer()?;
        let entry = installer::candidate(&file, Some((id, version, &hash)))?;
        Ok(Self {
            file,
            entry,
            _download: Some(folder),
        })
    }
}

impl Command {
    fn run(self, cancelled: &dyn Fn() -> bool) -> io::Result<Value> {
        let profile = catalog::authorize(&self.root)?;
        match self.verb.as_str() {
            "catalog-list" => catalog::list_command(profile, cancelled),
            "catalog-remove" => {
                catalog::online(profile)?.catalog_remove(&self.id, cancelled)?;
                Ok(json!({"ok":true, "id":self.id}))
            }
            "catalog-search" => {
                Ok(json!({"ok":true,"results":winget::search(&self.query, cancelled)?}))
            }
            "catalog-review" | "catalog-add" => {
                let candidate = match (self.file.is_empty(), self.winget_id.is_empty()) {
                    (false, true) => Candidate::local(self.file)?,
                    (true, false) => Candidate::winget(&self.winget_id, &self.version, cancelled)?,
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "Specify either --file or --winget and --version.",
                        ));
                    }
                };
                let mut entry = candidate.entry;
                if self.verb == "catalog-add" {
                    entry = catalog::online(profile)?.catalog_add(
                        &candidate.file,
                        entry,
                        cancelled,
                        &|_| {},
                    )?;
                }
                Ok(json!({"ok":true,"entry":entry.for_cli()}))
            }
            _ => Err(io::ErrorKind::InvalidInput.into()),
        }
    }
}

struct Reply {
    data: Vec<u8>,
    candidate: Option<Candidate>,
}

fn execute(
    request: Request,
    reviewed: Option<&Candidate>,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(i32),
) -> io::Result<Reply> {
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let mut candidate = None;
    let value = match request {
        Request::Search { query } => json!({"results": winget::search(&query, cancelled)?}),
        Request::Inspect { file } => candidate.insert(Candidate::local(file)?).view()?,
        Request::Download { id, version } => candidate
            .insert(Candidate::winget(&id, &version, cancelled)?)
            .view()?,
        Request::List { root } => {
            let client = catalog::online(catalog::authorize(&root)?)?;
            json!({"entries": client.catalog_list(cancelled)?})
        }
        Request::Remove { root, id } => {
            catalog::online(catalog::authorize(&root)?)?.catalog_remove(&id, cancelled)?;
            json!({"ok":true})
        }
        Request::Add { root } => {
            let candidate = reviewed.ok_or(io::ErrorKind::InvalidInput)?;
            let client = catalog::online(catalog::authorize(&root)?)?;
            let entry = client.catalog_add(
                &candidate.file,
                candidate.entry.clone(),
                cancelled,
                progress,
            )?;
            json!({"entry":entry})
        }
        Request::Command(command) => json!({"result":command.run(cancelled)?}),
        Request::Jobs { root, job } => {
            let client = catalog::online(catalog::authorize(&root)?)?;
            json!({"result":job.run(&client, cancelled)?})
        }
    };
    Ok(Reply {
        data: serde_json::to_vec(&value)?,
        candidate,
    })
}

type Cancelled = extern "system" fn() -> i32;

/// # Safety
/// The host lends the UTF-8 request, callbacks and, for upload, a live review
/// reply for this call. Data and size point to writable outputs.
/// The returned bytes remain valid until the host releases the reply once.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_maintenance_request(
    input: *const u8,
    len: usize,
    reviewed: *const c_void,
    cancelled: Option<Cancelled>,
    progress: Option<extern "system" fn(i32)>,
    data: *mut *const u8,
    size: *mut i32,
) -> *mut c_void {
    if input.is_null() || !(1..=256 * 1024).contains(&len) || data.is_null() || size.is_null() {
        return std::ptr::null_mut();
    }
    let Some(cancelled) = cancelled else {
        return std::ptr::null_mut();
    };
    let bytes = unsafe { slice::from_raw_parts(input, len) };
    let candidate = unsafe { reviewed.cast::<Reply>().as_ref() }.and_then(|r| r.candidate.as_ref());
    let reply = serde_json::from_slice(bytes)
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
        .and_then(|request| {
            execute(request, candidate, &|| cancelled() != 0, &|p| {
                if let Some(report) = progress {
                    report(p)
                }
            })
        })
        .unwrap_or_else(|e| Reply {
            data:
                json!({"error": e.to_string(), "cancelled": e.kind() == io::ErrorKind::Interrupted})
                    .to_string()
                    .into_bytes(),
            candidate: None,
        });
    unsafe {
        *data = reply.data.as_ptr();
        *size = reply.data.len() as i32;
    }
    Box::into_raw(Box::new(reply)).cast()
}

/// # Safety
/// Pass only a live reply returned by rd_maintenance_request, exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_maintenance_release(reply: *mut c_void) {
    if !reply.is_null() {
        drop(unsafe { Box::from_raw(reply.cast::<Reply>()) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn exact_user_download_requires_a_digest_and_owns_only_its_temp_files() {
        let hash = "ab".repeat(32);
        let info = format!("  Installer SHA256: {hash}\r\n");
        assert!(offline_hash(&format!("{info}Offline Distribution Supported: false")).is_err());
        assert!(offline_hash(&info.repeat(2)).is_err());
        assert!(offline_hash("Installer SHA256: missing").is_err());
        assert!(download("--override", "1.0", |_| unreachable!()).is_err());
        let (folder, expected) = download("Example.App", "1.0", |args| {
            assert_eq!(
                args[1..10],
                [
                    "--id",
                    "Example.App",
                    "--exact",
                    "--version",
                    "1.0",
                    "--scope",
                    "user",
                    "--architecture",
                    "x64"
                ]
            );
            if args[0] == "show" {
                return Ok(info.clone());
            }
            assert_eq!(args[0], "download");
            assert_eq!(
                args[10..12],
                ["--skip-dependencies", "--download-directory"]
            );
            fs::write(Path::new(args[12]).join("fixture.MSI"), b"fixture")?;
            Ok(String::new())
        })
        .unwrap();
        assert_eq!(expected, hash.to_ascii_uppercase());
        let path = folder.installer().unwrap();
        assert!(path.exists());
        fs::write(folder.dir.path().join("other.exe"), b"fixture").unwrap();
        assert!(folder.installer().is_err());
        drop(folder);
        assert!(!path.parent().unwrap().exists());

        let mut interrupted = None;
        let result = download("Example.App", "1.0", |args| {
            if args[0] == "show" {
                return Ok(info.clone());
            }
            interrupted = Some(PathBuf::from(args[12]));
            Err(io::ErrorKind::Interrupted.into())
        });
        assert!(result.is_err() && !interrupted.unwrap().exists());
    }
}
