//! Fixed product locations only. A complete inventory of an owned directory
//! is checked before removing anything under it. A junction or symlink aborts
//! cleanup, even when it points back inside the same installation.
use super::{
    Assets, BUILD, Guard, INVALID, PUBLISHER, Package, Paths, Registration, TRAY, legacy, links,
    need, package, previous, recovery_task, same, scm, service, slot, storage,
};
use crate::{firewall, user_context::folder};
use rd_update_job::{Product, durable, pin_file, verify_pinned};
use std::{
    fs, io,
    os::windows::{ffi::OsStringExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    ptr::null_mut,
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND},
        System::{Registry::*, Threading::CREATE_NO_WINDOW},
        UI::Shell::{FOLDERID_CommonPrograms, FOLDERID_Programs, FOLDERID_Startup},
    },
    core::w,
};

const LINK: &str = "Remote Debugger.lnk";

fn registry_result(code: u32) -> io::Result<()> {
    match code {
        0 | ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
        error => Err(io::Error::from_raw_os_error(error as i32)),
    }
}

fn remove_link(path: &Path, image: &Path, work: &Path, args: &str) -> io::Result<()> {
    storage::safe(path)?;
    if path.try_exists()? && links::matches(path, image, work, args)? {
        storage::remove(path)?;
    }
    Ok(())
}

fn collect(root: &Path, path: &Path, entries: &mut Vec<PathBuf>) -> io::Result<()> {
    need(path.starts_with(root) && path != root)?;
    storage::safe(path)?;
    if path.is_dir() {
        for entry in fs::read_dir(path)? {
            collect(root, &entry?.path(), entries)?;
        }
    }
    entries.push(path.to_owned());
    Ok(())
}

fn remove_owned_folder(parent: &Path, name: &str) -> io::Result<()> {
    need(matches!(name, "Support" | "Updater"))?;
    let dir = parent.join(name);
    storage::safe(&dir)?;
    if !dir.try_exists()? {
        return Ok(());
    }
    need(dir.is_dir())?;
    let mut entries = Vec::new();
    collect(parent, &dir, &mut entries)?;
    for item in entries {
        storage::safe(&item)?;
        if item.is_dir() {
            fs::remove_dir(&item)?;
        } else {
            storage::remove(&item)?;
        }
    }
    Ok(())
}

fn remove_empty(dir: &Path) -> io::Result<()> {
    storage::safe(dir)?;
    if dir.is_dir() && fs::read_dir(dir)?.next().is_none() {
        fs::remove_dir(dir)?;
    }
    Ok(())
}

fn unregister_user(legacy: &Path) -> io::Result<()> {
    const KEY: *const u16 = w!(
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{B12489BE-DF12-4DD2-AFD4-FB82B032BE05}_is1"
    );
    let mut text = vec![0u16; 32768];
    let mut bytes = (text.len() * 2) as u32;
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            KEY,
            w!("InstallLocation"),
            RRF_RT_REG_SZ,
            null_mut(),
            text.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if code != 0 {
        return registry_result(code);
    }
    let end = text.iter().position(|v| *v == 0).ok_or(INVALID)?;
    let dir = PathBuf::from(std::ffi::OsString::from_wide(&text[..end]));
    if dir == legacy {
        registry_result(unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, KEY) })?;
    }
    Ok(())
}

pub(crate) fn user_cleanup(p: &Paths) -> io::Result<i32> {
    need(!legacy::active(p)?)?;
    let legacy = service::legacy_path()?;
    let dir = legacy.parent().ok_or(INVALID)?.to_path_buf();
    let uninstall = dir.join("unins000.exe");
    storage::safe(&legacy)?;
    storage::safe(&uninstall)?;
    if legacy.try_exists()? {
        Product::inspect(&legacy, PUBLISHER)?;
        service::close_original(p)?;
        if uninstall.try_exists()? {
            // Only a signed uninstaller from the verified legacy directory,
            // running in the original unelevated account, can run its cleanup.
            let mut child = {
                let _lock = pin_file(&uninstall)?;
                verify_pinned(&uninstall, PUBLISHER)?;
                Command::new(&uninstall)
                    .current_dir(&dir)
                    .args([
                        "/VERYSILENT",
                        "/SUPPRESSMSGBOXES",
                        "/NORESTART",
                        "/CLOSEAPPLICATIONS",
                    ])
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()?
            };
            let end = Instant::now() + Duration::from_secs(120);
            while Instant::now() < end {
                if let Some(result) = child.try_wait()? {
                    need(result.success())?;
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
            need(child.try_wait()?.is_some_and(|s| s.success()))?;
        }
        if legacy.try_exists()? {
            Product::inspect(&legacy, PUBLISHER)?;
            storage::remove(&legacy)?;
        }
    }
    remove_link(
        &folder(&FOLDERID_Startup)?.join(LINK),
        &legacy,
        &dir,
        "--startup",
    )?;
    let programs = folder(&FOLDERID_Programs)?.join("Remote Debugger");
    remove_link(&programs.join(LINK), &legacy, &dir, "")?;
    unregister_user(&dir)?;
    remove_empty(&programs)?;
    remove_empty(&dir)?;
    Ok(0)
}

fn shortcuts(p: &Paths, user: Option<&Registration>) -> io::Result<()> {
    links::remove_startup(p)?;
    if let Some(user) = user {
        match service::registered_profile(user) {
            Ok(profile) => remove_link(
                &profile
                    .join(r"AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup")
                    .join(LINK),
                p.app(),
                &p.product,
                "--startup",
            )?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    remove_link(
        &folder(&FOLDERID_Startup)?.join(LINK),
        p.app(),
        &p.product,
        "--startup",
    )?;
    let start = folder(&FOLDERID_CommonPrograms)?.join(LINK);
    for image in [p.app(), &p.product.join(TRAY)] {
        remove_link(&start, image, &p.product, "")?;
    }
    Ok(())
}

pub(crate) fn uninstall(p: &Paths, assets: &Assets) -> io::Result<i32> {
    let lock = durable::update_lock(&p.product)?;
    // Resume an interrupted uninstall only under the exclusive lock.
    let removing = p.install.join("removing");
    if removing.try_exists()? {
        storage::read(&removing, 0)?;
        storage::remove(&removing)?;
    }
    legacy::require_installer_idle(p)?;
    let user = p
        .config()
        .try_exists()?
        .then(|| Registration::at(p, PUBLISHER, p.config()))
        .transpose()?;
    let package = Package::load(assets)?;
    let record = previous(p)
        .try_exists()?
        .then(|| Guard::read(&previous(p)))
        .transpose()?;
    if let Some(ref guard) = record {
        need(
            !guard.abort
                && storage::hash(p.app())? == guard.candidate
                && guard.slot()?.image == package.pins[package::DESKTOP],
        )?;
        super::desktop_idle(p, guard, true)?;
    }
    if service::workspace_running(p)? {
        return Ok(9);
    }
    service::desktop(p, true)?;
    service::stop(p)?;
    scm::remove_receiver(p)?;
    service::close_tray(p)?;
    scm::remove_broker(p)?;
    firewall::remove(p)?;
    shortcuts(p, user.as_ref())?;
    for name in [w!("AllWindowsUsers"), w!("RuntimeCache")] {
        registry_result(unsafe {
            RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, w!(r"SOFTWARE\RemoteDebugger"), name)
        })?;
    }
    let _ = recovery_task::update(p, false);
    let deadline = Instant::now() + Duration::from_secs(5);
    slot::remove_owned(&p.product.join(TRAY), &package.pins[TRAY], deadline)?;
    if let Some(guard) = record {
        guard.remove(p, &package)?;
        slot::remove_owned(&p.product.join(BUILD), &guard.slot()?.metadata, deadline)?;
    }
    scm::remove_updater(p)?;
    remove_owned_folder(&p.product, "Updater")?;
    remove_owned_folder(&p.product, "Support")?;
    let machine = p.state.parent().ok_or(INVALID)?;
    need(same(&machine.join("Support"), &p.state))?;
    remove_owned_folder(machine, "Support")?;
    drop(lock);
    storage::remove(&p.product.join("support-update.lock"))?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn removal_never_accepts_a_sibling_or_relative_path() {
        let root = tempfile::tempdir().unwrap();
        let other = root.path().join("elsewhere");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("keep"), b"keep").unwrap();
        assert!(remove_owned_folder(root.path(), "Support/../elsewhere").is_err());
        assert!(remove_owned_folder(root.path(), "elsewhere").is_err());
        fs::create_dir_all(root.path().join("Support/sub")).unwrap();
        fs::write(root.path().join("Support/sub/transaction"), b"owned").unwrap();
        remove_owned_folder(root.path(), "Support").unwrap();
        assert_eq!(fs::read(other.join("keep")).unwrap(), b"keep");
        assert!(!root.path().join("Support").exists());
    }
}
