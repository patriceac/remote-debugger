//! Verify and stage both images before disturbing a running desktop. Install,
//! repair and rollback all share one lock, commit decision and recovery path.
use crate::{
    journal::{Entry, Journal},
    legacy, require,
    security::{self, Registration},
    service,
    storage::{self, Cache, Paths, Release, stamp, suffix},
};
use rd_update_job::{Product, pin_file, verify_package, version};
use serde_json::json;
use std::{
    fs::File,
    io,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::ERROR_SHARING_VIOLATION,
    Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Update,
    Repair,
    Rollback,
}

pub struct Installer<'a> {
    pub paths: &'a Paths,
    pub pin: &'a str,
}

impl Installer<'_> {
    pub fn journal(&self) -> Journal<'_> {
        Journal(self.paths)
    }

    fn rollback_source(&self, current: &Release) -> io::Result<(PathBuf, Release)> {
        for image in &self.paths.targets[..2] {
            verify_package(image, &current.version, &current.sha256, self.pin)?;
        }
        let (app, broker, digest) = self.journal().rollback_pair(current, self.pin)?;
        let metadata = Product::inspect(&app, self.pin)?;
        let old = version(&metadata.version)?;
        require(old < version(&current.version)? && old[3] == 0)?;
        let number = format!("{}.{}.{}", old[0], old[1], old[2]);
        for image in [&app, &broker] {
            verify_package(image, &number, &digest, self.pin)?;
        }
        Ok((
            app,
            Release {
                version: number,
                sha256: digest,
            },
        ))
    }

    fn image(&self, path: &Path) -> io::Result<Release> {
        let file = pin_file(path)?;
        let product = Product::inspect(path, self.pin)?;
        Ok(Release {
            version: product.version,
            sha256: rd_update_job::digest(file)?,
        })
    }

    fn validate_repair(&self, next: &Release, registration: &Registration) -> io::Result<()> {
        let p = self.paths;
        let mut anchored = false;
        let mut observe = |old: &Release| {
            next.forward_or_same(old)?;
            anchored = true;
            Ok::<_, io::Error>(())
        };
        if let Some(cache) = Cache::load(p, self.pin) {
            observe(&cache.release)?;
        }
        self.journal().quarantine()?;
        if let Some(last) = self.journal().last()? {
            observe(&last.release)?;
        }
        for image in &p.targets[..2] {
            if let Ok(old) = self.image(image) {
                observe(&old)?;
            }
        }
        if !anchored {
            next.forward_or_same(&p.baseline()?)?;
        }
        if let Some(value) = registration.config["serviceVersion"].as_str()
            && let Ok(floor) = version(value)
        {
            require(version(&next.version)? >= floor)?;
        }
        for directory in [&p.support, &p.state] {
            security::directory(directory, Some(&registration.sid))?;
        }
        security::directory(&p.transactions(), None)
    }

    pub fn recover(&self) -> io::Result<bool> {
        if self.journal().pending()?.is_none() {
            return Ok(false);
        }
        let _lock = self.paths.lock()?;
        let Some(entry) = self.journal().pending()? else {
            return Ok(false);
        };
        require(!legacy::busy(self.paths, false)?)?;
        self.restore(&entry)?;
        Ok(true)
    }

    fn restore(&self, entry: &Entry) -> io::Result<()> {
        let p = self.paths;
        let journal = self.journal();
        if !journal.unchanged(entry)? {
            service::stop(p)?;
            service::desktop(p, true)?;
        }
        journal.restore(entry)?;
        // An unhealthy previous broker must not prevent a later forward fix.
        if entry.restart
            && service::running(p).is_ok_and(|r| !r)
            && Product::inspect(p.broker(), self.pin).is_ok()
        {
            let _ = service::start(p);
        }
        if entry.relaunch
            && let Ok(user) = Registration::read(p, self.pin)
            && Product::inspect(p.app(), self.pin).is_ok()
        {
            let _ = service::relaunch(p, &user);
        }
        Ok(())
    }

    fn allowed_update(&self, release: &Release) -> io::Result<bool> {
        let next = version(&release.version)?;
        let journal = self.journal();
        if journal.failed()?.as_ref() == Some(&release.sha256) {
            return Ok(false);
        }
        if let Some(last) = journal.last()?
            && (last.held_back_sha256.as_ref() == Some(&release.sha256)
                || next <= version(&last.release.version)?)
        {
            return Ok(false);
        }
        for image in &self.paths.targets[..2] {
            if let Ok(product) = Product::inspect(image, self.pin)
                && next <= version(&product.version)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub fn apply(&self, operation: Operation, requested: &Release) -> io::Result<&'static str> {
        let p = self.paths;
        let _lock = match p.lock() {
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {
                return Ok("deferred");
            }
            result => result?,
        };
        let repair = operation == Operation::Repair;
        if (repair && legacy::active(p)?)
            || (!repair && (self.journal().pending()?.is_some() || legacy::busy(p, true)?))
        {
            return Ok("deferred");
        }
        let (source, next) = match operation {
            Operation::Rollback => self.rollback_source(requested)?,
            Operation::Repair => (p.data.join("repair.exe"), requested.clone()),
            Operation::Update => (p.data.join("candidate.exe"), requested.clone()),
        };
        storage::safe(&source)?;
        let _pinned = pin_file(&source)?;
        let product = Product::verify(&source, &next.version, &next.sha256, self.pin)?;
        require(!service::standby(p)? || product.standby)?;
        let mut registration = Registration::read(p, self.pin)?;
        if repair {
            self.validate_repair(&next, &registration)?;
        }
        if operation == Operation::Update && !self.allowed_update(&next)? {
            return Ok("deferred");
        }
        let relaunch = service::desktop(p, false)? || service::starts_at_sign_in(&registration);
        let tmp = [suffix(p.app(), ".upgrade"), suffix(p.broker(), ".upgrade")];
        let stage = |target: &Path| -> io::Result<File> {
            storage::copy(&source, target)?;
            let _held = pin_file(target)?;
            verify_package(target, &next.version, &next.sha256, self.pin)?;
            File::options()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(target)
        };
        let result = (|| {
            let images = [stage(&tmp[0])?, stage(&tmp[1])?];
            if repair && !legacy::prepare_repair(p, self.pin)? {
                return Ok("deferred");
            }
            let held = (operation == Operation::Rollback).then_some(requested.sha256.as_str());
            let entry =
                self.journal()
                    .begin(&next, service::running(p)?, relaunch, held, repair)?;
            if legacy::busy(p, false)? {
                self.journal().abandon()?;
                return Ok("deferred");
            }
            // Once the journal is armed, finish the swap or roll back even
            // if the parent closes the cancellation pipe during shutdown.
            let swap = (|| {
                service::stop(p)?;
                service::desktop(p, true)?;
                require(!legacy::active(p)?)?;
                for (staged, dest) in tmp.iter().zip(&p.targets) {
                    security::replace(staged, dest, None)?;
                }
                let mut version = next.version.clone();
                if version.split('.').count() == 3 {
                    version.push_str(".0");
                }
                registration.config["serviceVersion"] = json!(version);
                let config = suffix(p.config(), ".upgrade");
                storage::write(&config, &registration.config)?;
                security::replace(&config, p.config(), Some(&registration.sid))?;
                storage::write(
                    &p.targets[3],
                    &json!({"version":next.version,"sourceCommit":product.source_commit,
                    "executableSha256":next.sha256}),
                )?;
                if repair {
                    service::configure(p, &registration)?;
                }
                service::start(p)?;
                self.journal().commit()
            })();
            if let Err(e) = swap {
                // Windows permits a rename from our handle, but not a
                // rollback over a file that is still held by this job.
                drop(images);
                self.restore(&entry)?;
                return Err(e);
            }
            Cache::save(p, self.pin, &next, [stamp(&images[0]), stamp(&images[1])]);
            Ok(if operation == Operation::Rollback {
                "rolledBack"
            } else {
                "installed"
            })
        })();
        for path in &tmp {
            let _ = storage::remove(path);
        }
        if relaunch && result.as_ref().is_ok_and(|outcome| *outcome != "deferred") {
            let _ = service::relaunch(p, &registration);
        }
        result
    }
}
