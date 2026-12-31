//! Only signed product files from the verified inventory can be installed
//! or removed. Backups and partial files are scoped to one validated GUID.
use super::{
    BUILD, DESKTOP, Guard, PUBLISHER, Package, Paths, Slot, desktop_idle, digest, links, need,
    package, recovery_task, scm, verify,
};
use rd_update_job::{
    pin_file,
    security::{self, Registration},
    storage,
};
use std::{
    fs::{self, File},
    io::{self, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

fn backup(p: &Paths, id: &str, name: &str) -> PathBuf {
    p.transactions().join(format!("{id}.old-{name}"))
}

fn partial(p: &Paths, id: &str, name: &str) -> PathBuf {
    p.product.join(format!("{name}.{id}.part"))
}

fn receipt(p: &Paths) -> PathBuf {
    p.state.join("provisioning-receipt.json")
}

fn create(path: &Path) -> io::Result<File> {
    storage::safe(path)?;
    File::options()
        .write(true)
        .share_mode(0)
        .create_new(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

fn snapshot(path: &Path, to: &Path) -> io::Result<String> {
    storage::safe(path)?;
    let held = pin_file(path)?;
    let hash = digest(&held)?;
    let mut output = create(to)?;
    let mut input = pin_file(path)?;
    need(io::copy(&mut input, &mut output)? == held.metadata()?.len())?;
    output.sync_all()?;
    drop(output);
    need(storage::hash(to)? == hash)?;
    Ok(hash)
}

fn optional_backup(path: &Path, to: &Path) -> io::Result<Option<String>> {
    storage::safe(path)?;
    path.try_exists()?.then(|| snapshot(path, to)).transpose()
}

pub(super) fn save(
    p: &Paths,
    id: &str,
    package: &Package<'_>,
    metadata: &[u8],
) -> io::Result<(Slot, String, String)> {
    security::directory(&p.transactions(), None)?;
    let save = |path: &Path, name: &str| snapshot(path, &backup(p, id, name));
    let app = save(p.app(), "app")?;
    need(save(p.broker(), "service")? == app)?;
    let updater = save(&scm::updater_path(p), "updater")?;
    let slot = Slot {
        image: package.pins[DESKTOP].clone(),
        metadata: digest(metadata)?,
        previous_configuration: Some(save(p.config(), "config")?),
        previous_receipt: optional_backup(&receipt(p), &backup(p, id, "receipt"))?,
        previous_metadata: optional_backup(&p.product.join(BUILD), &backup(p, id, "build"))?,
    };
    Ok((slot, app, updater))
}

pub(super) fn discard(p: &Paths, id: &str) {
    for name in ["app", "service", "config", "receipt", "build", "updater"] {
        let _ = storage::remove(&backup(p, id, name));
    }
}

pub(super) fn restore_file(src: &Path, dst: &Path, hash: &str) -> io::Result<()> {
    let tmp = storage::suffix(dst, ".restore");
    storage::copy(src, &tmp)?;
    need(storage::hash(&tmp)? == hash)?;
    storage::replace(&tmp, dst)
}

impl Guard {
    pub(super) fn verify_backups(
        &self,
        p: &Paths,
        package: &Package<'_>,
    ) -> io::Result<Registration> {
        self.validate()?;
        let slot = self.slot()?;
        need(slot.image == package.pins[DESKTOP])?;
        let path = |name| backup(p, &self.id, name);
        for (name, hash) in [
            ("app", &self.application),
            ("service", &self.service),
            ("updater", &self.previous_updater),
        ] {
            verify(&path(name), hash)?;
        }
        for (name, hash) in [
            ("config", slot.previous_configuration.as_ref()),
            ("receipt", slot.previous_receipt.as_ref()),
            ("build", slot.previous_metadata.as_ref()),
        ] {
            let path = path(name);
            storage::safe(&path)?;
            match hash {
                Some(hash) => need(storage::hash(&path)? == *hash)?,
                None => need(!path.try_exists()?)?,
            }
        }
        Registration::at(p, PUBLISHER, &path("config"))
    }

    pub(super) fn install(
        &self,
        p: &Paths,
        package: &Package<'_>,
        metadata: &[u8],
    ) -> io::Result<()> {
        let slot = self.slot()?;
        package::require_empty(p)?;
        let codecs = p.product.join("codecs");
        fs::create_dir(&codecs)?;
        security::permit_interactive(&codecs, true)?;
        for name in package::files().chain([BUILD]) {
            let part = partial(p, &self.id, name);
            let dst = p.product.join(name);
            let (bytes, hash) = if name == BUILD {
                (metadata, &slot.metadata)
            } else {
                ((package.assets)(name)?, &package.pins[name])
            };
            let mut out = create(&part)?;
            out.write_all(bytes)?;
            out.sync_all()?;
            drop(out);
            if package::IMAGES.contains(&name) {
                verify(&part, hash)?;
            } else {
                need(storage::hash(&part)? == *hash)?;
            }
            security::permit_interactive(&part, name != BUILD)?;
            if name == BUILD {
                storage::replace(&part, &dst)?;
            } else {
                links::publish_new(&part, &dst)?;
            }
        }
        Ok(())
    }

    pub(super) fn validate_recovery(
        &self,
        p: &Paths,
        package: &Package<'_>,
        partial_slot: bool,
    ) -> io::Result<Registration> {
        let user = self.verify_backups(p, package)?;
        verify(&recovery_task::worker(p), &self.candidate)?;
        if !partial_slot {
            verify(p.app(), &self.candidate)?;
            verify(p.broker(), &self.candidate)?;
        }
        desktop_idle(p, self, partial_slot)?;
        for name in package::files().chain([BUILD]) {
            storage::safe(&p.product.join(name))?;
            storage::safe(&partial(p, &self.id, name))?;
        }
        Ok(user)
    }

    pub(super) fn remove(&self, p: &Paths, package: &Package<'_>) -> io::Result<()> {
        desktop_idle(p, self, true)?;
        // The desktop and its dialog modules can briefly remain mapped.
        let until = Instant::now() + Duration::from_secs(5);
        for name in package::files().rev() {
            remove_owned(&p.product.join(name), &package.pins[name], until)?;
            storage::remove(&partial(p, &self.id, name))?;
        }
        storage::remove(&partial(p, &self.id, BUILD))?;
        if self.slot()?.previous_metadata.is_none() {
            remove_owned(&p.product.join(BUILD), &self.slot()?.metadata, until)?;
        }
        let folder = p.product.join("codecs");
        storage::safe(&folder)?;
        if folder.try_exists()? && fs::read_dir(&folder)?.next().is_none() {
            fs::remove_dir(&folder)?;
        }
        Ok(())
    }

    pub(super) fn restore_updater(&self, p: &Paths) -> io::Result<()> {
        let dst = storage::suffix(&scm::updater_path(p), ".new");
        storage::copy(&backup(p, &self.id, "updater"), &dst)?;
        scm::swap_updater(p, &self.previous_updater, PUBLISHER)
    }

    pub(super) fn restore_files(&self, p: &Paths, user: &Registration) -> io::Result<()> {
        let restore = |name: &str, target: &Path, hash: &str| {
            restore_file(&backup(p, &self.id, name), target, hash)
        };
        restore("app", p.app(), &self.application)?;
        restore("service", p.broker(), &self.service)?;
        user.restore(p)?;
        let slot = self.slot()?;
        if let Some(hash) = &slot.previous_receipt {
            restore("receipt", &receipt(p), hash)?;
        }
        if let Some(hash) = &slot.previous_metadata {
            restore("build", &p.product.join(BUILD), hash)?;
        }
        Ok(())
    }
}

pub(super) fn remove_owned(path: &Path, hash: &str, until: Instant) -> io::Result<()> {
    let attempt = || {
        storage::safe(path)?;
        if path.try_exists()? && storage::hash(path)? == hash {
            storage::remove(path)?;
        }
        Ok::<_, io::Error>(())
    };
    loop {
        match attempt() {
            Err(e)
                if Instant::now() < until
                    && matches!(e.raw_os_error(), Some(5 | 32 | 33 | 1224)) =>
            {
                thread::sleep(Duration::from_millis(100))
            }
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_upgrade_does_not_remove_an_unrecognized_or_changed_file() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("RemoteDebugger.Desktop.exe");
        let saved = dir.path().join("prior");
        fs::write(&image, b"release").unwrap();
        let hash = snapshot(&image, &saved).unwrap();
        fs::write(&image, b"independent").unwrap();
        remove_owned(&image, &hash, Instant::now()).unwrap();
        assert_eq!(fs::read(&image).unwrap(), b"independent");
        fs::write(&saved, b"tampered").unwrap();
        assert_eq!(
            restore_file(&saved, &image, &hash).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(fs::read(&image).unwrap(), b"independent");
        fs::write(&saved, b"release").unwrap();
        restore_file(&saved, &image, &hash).unwrap();
        remove_owned(&image, &hash, Instant::now()).unwrap();
        assert!(!image.exists());
    }
}
