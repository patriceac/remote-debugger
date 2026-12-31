//! The catalog UI and maintenance client review local files or exact WinGet
//! releases. Only the download operation owns a directory to clean up.
#[path = "../../desktop-cli/src/winget.rs"]
mod winget;

use crate::installer;
use rd_controller::catalog::{Entry, label};
use serde_json::Value;
use std::{
    fs::{self, File},
    io,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::PathBuf,
};
use tempfile::TempDir;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_SHARE_WRITE,
};
#[cfg(any(test, feature = "native-host"))]
use {crate::maintenance_client, rd_controller::catalog, serde_json::json, std::path::Path};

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

pub(crate) fn search(query: &str, cancelled: &dyn Fn() -> bool) -> io::Result<Vec<Value>> {
    winget::search(query, cancelled)
}

// Keep a downloaded installer pinned throughout review and upload.
pub(crate) struct Candidate {
    pub(crate) file: PathBuf,
    pub(crate) entry: Entry,
    _download: Option<Download>,
}

impl Candidate {
    pub(crate) fn local(file: String) -> io::Result<Self> {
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

    pub(crate) fn winget(
        id: &str,
        version: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<Self> {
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

// Decide ownership before reading a profile. No recognized request can be
// retried by another client after authorization, I/O or cancellation.
#[cfg(any(test, feature = "native-host"))]
pub(crate) fn cli(
    args: &[String],
    root: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Option<io::Result<Value>> {
    let [prefix, verb, options @ ..] = args else {
        return None;
    };
    if prefix != "cli"
        || !matches!(
            verb.as_str(),
            "catalog-list"
                | "catalog-remove"
                | "catalog-search"
                | "catalog-review"
                | "catalog-add"
                | "maintenance-status"
                | "maintenance-cancel"
                | "maintenance-repair"
                | "maintenance-rollback"
        )
    {
        return None;
    }
    Some(execute(verb, options, root, cancelled))
}

#[cfg(any(test, feature = "native-host"))]
fn execute(
    verb: &str,
    options: &[String],
    root: &Path,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<Value> {
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let find = |key: &str| {
        options
            .windows(2)
            .find(|pair| pair[0] == key)
            .map(|pair| pair[1].as_str())
    };
    let option = |key: &str| find(key).unwrap_or_default();
    let scoped = find("--data-root").map(std::path::absolute).transpose()?;
    let profile = catalog::authorize(scoped.as_deref().unwrap_or(root))?;
    match verb {
        "catalog-list" => catalog::list_command(profile, cancelled),
        "catalog-remove" => {
            let id = option("--id");
            catalog::online(profile)?.catalog_remove(id, cancelled)?;
            Ok(json!({"ok":true, "id":id}))
        }
        "catalog-search" => Ok(json!({"ok":true,"results":search(option("--query"), cancelled)?})),
        "catalog-review" | "catalog-add" => {
            let candidate = match (option("--file"), option("--winget")) {
                (file, "") if !file.is_empty() => Candidate::local(file.to_owned())?,
                ("", id) if !id.is_empty() => {
                    Candidate::winget(id, option("--version"), cancelled)?
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Specify either --file or --winget and --version.",
                    ));
                }
            };
            let mut entry = candidate.entry;
            if verb == "catalog-add" {
                entry = catalog::online(profile)?.catalog_add(
                    &candidate.file,
                    entry,
                    cancelled,
                    &|_| {},
                )?;
            }
            Ok(json!({"ok":true,"entry":entry.for_cli()}))
        }
        _ => maintenance_client::cli(&catalog::online(profile)?, verb, option, cancelled),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_claims_only_its_verbs_and_stops_before_io_on_cancellation() {
        let root = Path::new("");
        for verb in [
            "catalog-list",
            "catalog-search",
            "catalog-review",
            "catalog-add",
            "catalog-remove",
            "maintenance-status",
            "maintenance-cancel",
            "maintenance-repair",
            "maintenance-rollback",
        ] {
            let args = ["cli".into(), verb.into()];
            assert_eq!(
                cli(&args, root, &|| true).unwrap().unwrap_err().kind(),
                io::ErrorKind::Interrupted
            );
        }
        assert!(
            cli(
                &["cli".into(), "maintenance-install".into()],
                root,
                &|| panic!()
            )
            .is_none()
        );
        assert!(
            cli(
                &["cli".into(), "maintenance-check-local".into()],
                root,
                &|| panic!()
            )
            .is_none()
        );
        let scope = tempfile::tempdir().unwrap();
        let args = [
            "cli".into(),
            "catalog-add".into(),
            "--data-root".into(),
            scope.path().to_str().unwrap().into(),
        ];
        assert_eq!(
            cli(&args, root, &|| false).unwrap().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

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
