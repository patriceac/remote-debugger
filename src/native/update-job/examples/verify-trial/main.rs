//! Build-only, offline PC-PATRICE verifier. Never installed as an updater verb.
//! Nothing in this process loads, launches, signs, or writes a candidate image.
mod manifest;
#[cfg(test)]
mod tests;

use manifest::{Build, CODECS, Native};
use rd_update_job::{SignedImageIdentity, digest, pin_file};
use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::{self, Read, Seek},
    os::windows::{ffi::OsStringExt, fs::MetadataExt},
    path::{Component, Path, PathBuf, Prefix},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
    System::SystemInformation::{ComputerNameNetBIOS, GetComputerNameExW},
    UI::Shell::{CSIDL_PROGRAM_FILES, SHGetFolderPathW},
};

const VERSION: &str = "0.12.7";
const PUBLISHER: &str = "772169E21DEBE5D4E39D74BE04F168038C539552844CA06F86766A5FAEAD36EC";
const NOTICE: &str = "RemoteDebugger.Notice.dll";
const FRAME_PREP: &str = "RemoteDebugger.FramePrep.dll";
const LEGACY_SERVICE: &str = "RemoteDebugger.Service.dll";

fn check(ok: bool, message: &str) -> io::Result<()> {
    ok.then_some(())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, message.to_owned()))
}

fn local(path: &Path) -> io::Result<()> {
    check(
        path.is_absolute()
            && matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
            && !path.components().any(|c| c == Component::ParentDir),
        "Expected an absolute local path",
    )?;
    // Check parents before asking Windows to resolve their children.
    for parent in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        check(
            fs::symlink_metadata(parent)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Redirected trial path refused",
        )?;
    }
    Ok(())
}

fn input(path: &Path) -> io::Result<File> {
    local(path)
        .and_then(|_| pin_file(path))
        .map_err(|e| io::Error::new(e.kind(), format!("Cannot pin {}: {e}", path.display())))
}

fn pinned(path: &Path, expected: &str) -> io::Result<()> {
    check(
        digest(input(path)?)? == expected,
        &format!("SHA-256 mismatch for {}", path.display()),
    )
}

fn image(
    path: &Path,
    role: &str,
    expected: Option<&str>,
    companion: Option<&str>,
) -> io::Result<String> {
    let mut held = input(path)?;
    let hash = digest(&held)?;
    check(
        expected.is_none_or(|h| hash == h),
        &format!("SHA-256 mismatch for {}", path.display()),
    )?;
    let info = SignedImageIdentity::inspect(path, PUBLISHER).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!(
                "Publisher, signature or PE verification failed for {}: {e}",
                path.display()
            ),
        )
    })?;
    let (product, original, version, description) = match role {
        "Host" => (
            "RemoteDebugger",
            "RemoteDebugger.dll",
            "0.12.7.0",
            "RemoteDebugger",
        ),
        "Desktop" => (
            "RemoteDebugger",
            "RemoteDebugger.Desktop.exe",
            VERSION,
            "Remote Debugger",
        ),
        "Notice" => ("RemoteDebugger", NOTICE, "0.12.7.0", "Remote Debugger"),
        "FramePrep" => ("RemoteDebugger", FRAME_PREP, "0.12.7.0", "Remote Debugger"),
        "Service" => (
            "RemoteDebugger",
            LEGACY_SERVICE,
            "0.12.7.0",
            "Remote Debugger",
        ),
        "Tray" => (
            "Remote Debugger",
            "RemoteDebugger.Tray.exe",
            VERSION,
            "Remote Debugger Tray",
        ),
        "Standby" => (
            "Remote Debugger",
            "RemoteDebugger.Standby.exe",
            VERSION,
            "Remote Debugger background support service",
        ),
        "Updater" => (
            "RemoteDebugger.Updater",
            "RemoteDebugger.Updater.dll",
            "1.2.0.0",
            "Remote Debugger Updater",
        ),
        "UpdateJob" => (
            "RemoteDebugger.Updater",
            "RemoteDebugger.Updater.dll",
            "1.2.0.0",
            "Remote Debugger Update Job",
        ),
        // The pre-desktop 0.12.7 rollback slot contained the signed managed job.
        "PreviousJob" => (
            "RemoteDebugger.Updater",
            "RemoteDebugger.Updater.dll",
            "1.2.0.0",
            "RemoteDebugger.Updater",
        ),
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    check(
        info.product == product
            && info.original == original
            && info.file_version == version
            && info.description == description
            && (role != "Host"
                || info.comments.as_deref() == Some("RemoteDebugger.Windows.standby-v1")),
        &format!(
            "Wrong signed product, role or version for {role} at {}",
            path.display()
        ),
    )?;
    if let Some(pin) = companion {
        check(
            held.metadata()?.len() <= 64 * 1024 * 1024 && rd_update_job::digest_id(pin),
            "Invalid companion pin or image length",
        )?;
        held.rewind()?;
        let mut bytes = Vec::new();
        held.read_to_end(&mut bytes)?;
        check(
            bytes
                .windows(pin.len())
                .any(|window| window == pin.as_bytes()),
            &format!("The signed {role} does not pin its intended companion"),
        )?;
    }
    Ok(hash)
}

fn codecs(dir: &Path) -> io::Result<()> {
    local(dir)?;
    let mut found = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        check(
            CODECS.iter().any(|(name, _)| entry.file_name() == *name),
            &format!("Unexpected entry in {}", dir.display()),
        )?;
        found += 1;
    }
    check(
        found == CODECS.len(),
        &format!("Incomplete codec directory {}", dir.display()),
    )?;
    for (name, hash) in CODECS {
        pinned(&dir.join(name), hash)?;
    }
    Ok(())
}

fn verify_files(root: &Path, build: &Build, installed: bool) -> io::Result<()> {
    build.validate()?;
    let (release, payload, desktop) = if installed {
        (root.to_owned(), root.to_owned(), root.to_owned())
    } else {
        (
            root.join(r"guarded\release"),
            root.join(r"guarded\payload"),
            root.join("native-desktop"),
        )
    };
    pinned(&release.join("RemoteDebugger.publisher.cer"), PUBLISHER)?;
    let host = release.join("RemoteDebugger.exe");
    let _held = input(&host)?;
    image(&host, "Host", Some(&build.executable_sha256), None)?;
    // Earlier installed hosts predate the native ProductVersion convention.
    if !installed {
        let product = rd_update_job::Product::inspect(&host, PUBLISHER)?;
        build.check_revision(product.source_commit.as_deref())?;
    }
    let support = if installed {
        payload.join("Support")
    } else {
        payload.clone()
    };
    let updater = if installed {
        payload.join("Updater")
    } else {
        payload.clone()
    };
    if installed {
        image(
            &support.join("RemoteDebugger.Support.exe"),
            "Host",
            Some(&build.executable_sha256),
            None,
        )?;
        // Earlier installed slots can predate individual DLLs. Their old digests
        // belong to the signed host's rollback record, not build-info.json.
        for (name, role) in [
            (NOTICE, "Notice"),
            (FRAME_PREP, "FramePrep"),
            (LEGACY_SERVICE, "Service"),
        ] {
            let path = root.join(name);
            match fs::symlink_metadata(&path) {
                Ok(_) => {
                    check(
                        build.desktop_sha256.is_some(),
                        "Unexpected native desktop DLL in a bare trial",
                    )?;
                    image(&path, role, None, None)?;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    } else {
        check(
            matches!(fs::symlink_metadata(desktop.join(LEGACY_SERVICE)), Err(e) if e.kind() == io::ErrorKind::NotFound),
            "A new desktop stage must not contain the retired service DLL",
        )?;
    }
    let hashes = &build.payload_sha256;
    image(
        &support.join("RemoteDebugger.Standby.exe"),
        "Standby",
        Some(&hashes.standby),
        None,
    )?;
    let job = if installed && build.desktop_sha256.is_none() {
        "PreviousJob"
    } else {
        "UpdateJob"
    };
    image(
        &updater.join("RemoteDebugger.UpdateJob.exe"),
        job,
        Some(&hashes.update_job),
        None,
    )?;
    image(
        &updater.join("RemoteDebugger.Updater.exe"),
        "Updater",
        Some(&hashes.updater),
        Some(&hashes.update_job),
    )?;
    image(
        &payload.join("RemoteDebugger.Tray.exe"),
        "Tray",
        Some(&hashes.tray),
        build.desktop_sha256.as_deref(),
    )?;
    if let Some(hash) = &build.desktop_sha256 {
        image(
            &desktop.join("RemoteDebugger.Desktop.exe"),
            "Desktop",
            Some(hash),
            None,
        )?;
        codecs(&desktop.join("codecs"))?;
        if !installed {
            pinned(&desktop.join("RemoteDebugger.Tray.exe"), &hashes.tray)?;
        }
    }
    Ok(())
}

fn installation() -> io::Result<PathBuf> {
    let mut name = [0; 256];
    let mut len = name.len() as u32;
    let mut path = [0; 260];
    // Both Windows calls write to bounded stack arrays. Do not resolve the
    // computer or installation through caller-controlled environment variables.
    unsafe {
        if GetComputerNameExW(ComputerNameNetBIOS, name.as_mut_ptr(), &mut len) == 0 {
            return Err(io::Error::last_os_error());
        }
        check(
            cfg!(target_pointer_width = "64")
                && name[..len as usize]
                    .iter()
                    .copied()
                    .eq("PC-PATRICE".encode_utf16()),
            "Guarded packaging requires PC-PATRICE and a native 64-bit verifier",
        )?;
        let hr = SHGetFolderPathW(
            null_mut(),
            CSIDL_PROGRAM_FILES as i32,
            null_mut(),
            0,
            path.as_mut_ptr(),
        );
        if hr != 0 {
            return Err(io::Error::from_raw_os_error(hr));
        }
    }
    let end = path
        .iter()
        .position(|&n| n == 0)
        .ok_or(io::ErrorKind::InvalidData)?;
    Ok(PathBuf::from(OsString::from_wide(&path[..end])).join("RemoteDebugger"))
}

fn stage() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
        .join(r"artifacts\dogfood\0127")
}

fn run() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [verb, role, file] if verb == "image" => {
            let role = role.to_str().ok_or(io::ErrorKind::InvalidInput)?;
            println!("{}", image(Path::new(file), role, None, None)?);
        }
        [verb] | [verb, _] if verb == "guarded" => {
            let base = installation()?;
            let mut root = stage();
            if let Some(name) = args.get(1) {
                let name = name.to_str().ok_or(io::ErrorKind::InvalidInput)?;
                check(
                    !name.is_empty()
                        && name
                            .bytes()
                            .all(|n| n.is_ascii_alphanumeric() || matches!(n, b'-' | b'_')),
                    "Invalid local trial stage",
                )?;
                root.push(name);
                rd_update_job::durable::safe(&root)?;
            }
            let existing: Build = manifest::read(&base.join("build-info.json"))?;
            let next: Build = manifest::read(&root.join(r"guarded\release\build-info.json"))?;
            let native: Native = manifest::read(&root.join(r"native-desktop\trial.json"))?;
            let (desktop, notice, frame_prep) = next.candidate(&native)?;
            check(
                existing.executable_sha256 == native.paired_sha256,
                "The installed host changed since this desktop was staged",
            )?;
            verify_files(&base, &existing, true)?;
            verify_files(&root, &next, false)?;
            for (name, role, hash) in [
                (NOTICE, "Notice", notice),
                (FRAME_PREP, "FramePrep", frame_prep),
            ] {
                image(
                    &root.join("native-desktop").join(name),
                    role,
                    Some(hash),
                    None,
                )?;
            }
            println!(
                "{}",
                serde_json::json!({"version": VERSION, "desktopSha256": desktop, "publisher": PUBLISHER})
            );
        }
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    }
    Ok(())
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Trial verification failed: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
