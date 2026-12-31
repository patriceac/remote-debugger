//! Atomic publication of the two product shortcuts. A custom Start menu
//! shortcut must survive an upgrade and its rollback unchanged.
use super::{INVALID, PUBLISHER, Paths, TRAY, elevated, need, same, startup_link};
use crate::{explorer::Apartment, user_context::folder};
use rd_update_job::{pin_file, storage, verify_pinned};
use std::{
    ffi::OsString,
    fs, io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows::{
    Win32::{
        System::Com::*,
        UI::Shell::{IShellLinkW, SLGP_RAWPATH, ShellLink},
    },
    core::{HSTRING, Interface},
};
use windows_sys::Win32::UI::Shell::{FOLDERID_CommonPrograms, FOLDERID_Startup};

fn attributes(path: &Path) -> io::Result<(PathBuf, PathBuf, OsString)> {
    fn value(text: &[u16]) -> io::Result<OsString> {
        let end = text.iter().position(|v| *v == 0).ok_or(INVALID)?;
        Ok(OsString::from_wide(&text[..end]))
    }
    storage::safe(path)?;
    let _hold = pin_file(path)?;
    let _apartment = Apartment::open()?;
    // Read the stored path without invoking Resolve or searching the network.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.cast::<IPersistFile>()?.Load(
            &HSTRING::from(path.as_os_str()),
            STGM_READ | STGM_SHARE_DENY_WRITE,
        )?;
        let mut text = vec![0u16; 32768];
        link.GetPath(&mut text, null_mut(), SLGP_RAWPATH.0 as u32)?;
        let target = value(&text)?;
        text.fill(0);
        link.GetWorkingDirectory(&mut text)?;
        let working = value(&text)?;
        text.fill(0);
        link.GetArguments(&mut text)?;
        Ok((target.into(), working.into(), value(&text)?))
    }
}

pub(super) fn matches(path: &Path, target: &Path, working: &Path, args: &str) -> io::Result<bool> {
    let (image, directory, arguments) = attributes(path)?;
    Ok(same(&image, target) && same(&directory, working) && arguments == args)
}

fn stage(path: &Path, target: &Path, work: &Path, args: &str) -> io::Result<()> {
    storage::safe(path)?;
    need(!path.try_exists()?)?;
    let _apartment = Apartment::open()?;
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(target.as_os_str()))?;
        link.SetWorkingDirectory(&HSTRING::from(work.as_os_str()))?;
        link.SetArguments(&HSTRING::from(args))?;
        link.cast::<IPersistFile>()?
            .Save(&HSTRING::from(path.as_os_str()), true)?;
    }
    need(matches(path, target, work, args)?)
}

pub(crate) fn write_startup_link(path: &Path, target: &Path) -> io::Result<()> {
    let p = Paths::system()?;
    storage::safe(path)?;
    storage::safe(target)?;
    if same(target, p.app()) {
        need(
            !elevated()?
                && same(
                    path,
                    &folder(&FOLDERID_Startup)?.join("Remote Debugger.lnk"),
                ),
        )?;
    } else {
        need(elevated()? && same(target, &p.product.join(TRAY)) && same(path, &startup_link()?))?;
    }
    let _image = pin_file(target)?;
    verify_pinned(target, PUBLISHER)?;
    let directory = path.parent().ok_or(INVALID)?;
    fs::create_dir_all(directory)?;
    if path.try_exists()? {
        return need(matches(path, target, &p.product, "--startup")?);
    }
    let tmp = directory.join(format!("Remote Debugger.{}.part.lnk", super::unique_id()?));
    stage(&tmp, target, &p.product, "--startup")?;
    // Never overwrite an independently created shortcut.
    let result = publish_new(&tmp, path);
    if result.is_err() {
        let _ = storage::remove(&tmp);
    }
    result
}

pub(super) fn check_startup(p: &Paths) -> io::Result<()> {
    need(matches(
        &startup_link()?,
        &p.product.join(TRAY),
        &p.product,
        "--startup",
    )?)
}

pub(super) fn remove_startup(p: &Paths) -> io::Result<()> {
    let path = startup_link()?;
    if path.try_exists()? && matches(&path, &p.product.join(TRAY), &p.product, "--startup")? {
        storage::remove(&path)?;
    }
    Ok(())
}

pub(super) fn publish_new(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    storage::safe(source)?;
    storage::safe(target)?;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    if unsafe {
        MoveFileExW(
            wide(source).as_ptr(),
            wide(target).as_ptr(),
            MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn switch(p: &Paths, id: &str, restore: bool) -> io::Result<()> {
    need(rd_update_job::journal::guid(id))?;
    let folder = folder(&FOLDERID_CommonPrograms)?;
    storage::safe(&folder)?;
    if !folder.is_dir() {
        return Ok(());
    }
    let target = folder.join("Remote Debugger.lnk");
    let tmp = folder.join(format!("Remote Debugger.{id}.part.lnk"));
    storage::safe(&target)?;
    storage::safe(&tmp)?;
    let tray = p.product.join(TRAY);
    let (from, to) = if restore {
        (tray.as_path(), p.app())
    } else {
        (p.app(), tray.as_path())
    };
    let standard = |path: &Path, image: &Path| matches(path, image, &p.product, "");
    if tmp.try_exists()? {
        if !restore || !(standard(&tmp, from)? || standard(&tmp, to)?) {
            return Ok(());
        }
        storage::remove(&tmp)?;
    }
    let existing = target.try_exists()?;
    if existing && !standard(&target, from)? {
        return Ok(());
    }
    stage(&tmp, to, &p.product, "")?;
    if !existing {
        publish_new(&tmp, &target)
    } else if standard(&target, from)? {
        storage::replace(&tmp, &target)
    } else {
        storage::remove(&tmp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_shortcut_keeps_its_exact_working_directory_and_arguments() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("Remote Debugger.lnk");
        let target = folder.path().join("RemoteDebugger.exe");
        fs::write(&target, b"fixture").unwrap();
        stage(&file, &target, folder.path(), "--startup").unwrap();
        assert!(matches(&file, &target, folder.path(), "--startup").unwrap());
        assert!(!matches(&file, &target, folder.path(), "").unwrap());
        assert!(!matches(&file, &target, &folder.path().join("other"), "--startup").unwrap());
        assert!(!matches(&file, &folder.path().join(TRAY), folder.path(), "--startup").unwrap());
        assert!(stage(&file, &target, folder.path(), "").is_err());
    }
}
