//! Single-writer installer journal. Stage and authenticate the complete
//! rollback set before publishing the pending decision. A missed timer or
//! reused PID can never commit a replacement.
use super::{
    BUILD, Cache, Guard, INVALID, PUBLISHER, Package, Paths, STABLE, TRIAL, digest, legacy, links,
    need, package, pending, previous, recovery_task, registered_version, scm, service, slot,
    standby, storage, unique_id, verify,
};
use rd_update_job::{security, storage::Release};
use std::{
    fs::File,
    io,
    path::Path,
    thread,
    time::{Duration, Instant},
};
use time::OffsetDateTime;

// A stable installation can have a pre-desktop recovery record with no
// updater or trial fields. It is never authority to recover a local trial.
// Only its validated backup filename prefix is needed after a new commit.
pub(super) fn previous_id(path: &Path) -> io::Result<Option<String>> {
    #[derive(serde::Deserialize)]
    struct Previous {
        id: String,
        publisher: String,
    }

    if !path.try_exists()? {
        return Ok(None);
    }
    let old: Previous = storage::decode(&storage::read(path, 65536)?)?;
    need(super::guid(&old.id) && old.publisher == PUBLISHER)?;
    Ok(Some(old.id))
}

fn step(label: &'static str) -> impl FnOnce(io::Error) -> io::Error {
    move |err| io::Error::new(err.kind(), format!("{label} failed ({err})"))
}

fn lock(p: &Paths) -> io::Result<File> {
    // Setup shares the updater's writer lock, but never uses its private job store.
    storage::safe(&p.install)?;
    for target in &p.targets {
        storage::safe(target)?;
    }
    let end = Instant::now() + Duration::from_secs(35);
    loop {
        match rd_update_job::durable::update_lock(&p.product) {
            Err(e) if matches!(e.raw_os_error(), Some(32 | 33)) && Instant::now() < end => {
                thread::sleep(Duration::from_millis(100))
            }
            result => return result,
        }
    }
}

#[test]
fn setup_excludes_other_writers_without_the_private_job_store() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let paths = Paths::new(dir.path().into(), dir.path().into());
    std::fs::create_dir(&paths.product)?;
    let writer = lock(&paths)?;
    assert!(!paths.data.try_exists()?);
    assert!(matches!(
        rd_update_job::durable::update_lock(&paths.product)
            .unwrap_err()
            .raw_os_error(),
        Some(32 | 33)
    ));
    drop(writer);
    rd_update_job::durable::update_lock(&paths.product).map(drop)
}

/// A pending marker belongs exclusively to its live installer. Refresh may
/// publish the new broker only while both the previous state and candidate
/// still match the snapshot. It cannot adopt a pending foreign operation.
pub(crate) fn refresh_owned(
    p: &Paths,
    refresh: impl FnOnce(bool) -> io::Result<()>,
) -> io::Result<()> {
    let _lock = rd_update_job::durable::update_lock(&p.product)?;
    let marker = pending(p);
    if !marker.try_exists()? {
        legacy::require_installer_idle(p)?;
        return refresh(false);
    }
    let mut guard = Guard::read(&marker)?;
    let slot = guard.slot()?;
    legacy::require_refresh_idle(p, false)?;
    need(
        guard.active()?
            && storage::hash(p.app())? == guard.candidate
            && storage::hash(p.broker())? == guard.service
            && Some(&storage::hash(p.config())?) == slot.previous_configuration.as_ref()
            && storage::hash(&p.product.join(BUILD))? == slot.metadata,
    )?;
    verify(&recovery_task::worker(p), &guard.candidate)?;
    let result = refresh(true);
    if result.is_err() {
        guard.abort(p)?;
    }
    result
}

fn install_copy(src: &Path, dst: &Path, hash: &str) -> io::Result<()> {
    let next = storage::suffix(dst, ".upgrade");
    storage::copy(src, &next)?;
    verify(&next, hash)?;
    storage::replace(&next, dst)
}

fn images(p: &Paths, hash: &str) -> io::Result<[Option<String>; 2]> {
    Ok([
        storage::stamp(&verify(p.app(), hash)?),
        storage::stamp(&verify(p.broker(), hash)?),
    ])
}

fn cache(p: &Paths, hash: &str, version: [u32; 4], stamps: [Option<String>; 2]) {
    let [major, minor, build, _] = version;
    Cache::save(
        p,
        PUBLISHER,
        &Release {
            version: format!("{major}.{minor}.{build}"),
            sha256: hash.to_owned(),
        },
        stamps,
    );
}

impl Guard {
    fn active(&self) -> io::Result<bool> {
        self.active_at(OffsetDateTime::now_utc(), legacy::process_start)
    }

    pub(super) fn active_at(
        &self,
        now: OffsetDateTime,
        observe: impl FnOnce(u32) -> io::Result<Option<i64>>,
    ) -> io::Result<bool> {
        // A protected process may have reused the old PID. Neither explicit
        // abort nor expiry may be held hostage by a failed process query.
        Ok(!self.abort
            && self.deadline > now
            && self.owner_start > 0
            && observe(self.owner)? == Some(self.owner_start))
    }

    fn arm(
        p: &Paths,
        package: &Package<'_>,
        owner: u32,
        exe: &Path,
        hash: String,
        metadata: &[u8],
    ) -> io::Result<Self> {
        legacy::require_installer_idle(p).map_err(step("Check pending operations"))?;
        standby::require_stable(p).map_err(step("Verify stable installation"))?;
        package::require_empty(p).map_err(step("Check previous desktop removal"))?;
        let owner_start = legacy::process_start(owner)
            .map_err(step("Identify setup process"))?
            .ok_or(INVALID)?;
        let id = unique_id()?;
        let relaunch = service::desktop(p, false).map_err(step("Check running desktop"))?;
        let prepare = || -> io::Result<Self> {
            let (slot, stable, previous_updater) =
                slot::save(p, &id, package, metadata).map_err(step("Save rollback files"))?;
            let record = Guard {
                id: id.clone(),
                transaction_id: None,
                owner,
                owner_start,
                deadline: OffsetDateTime::now_utc() + time::Duration::minutes(15),
                candidate: hash,
                application: stable.clone(),
                service: stable,
                publisher: PUBLISHER.into(),
                relaunch,
                abort: false,
                previous_updater,
                desktop: Some(slot),
            };
            record
                .verify_backups(p, package)
                .map_err(step("Verify rollback files"))?;
            install_copy(exe, &recovery_task::worker(p), &record.candidate)
                .map_err(step("Install recovery worker"))?;
            recovery_task::register(p).map_err(step("Register recovery task"))?;
            need(record.active()? && !legacy::active(p)?)?;
            storage::write(&pending(p), &record).map_err(step("Save pending upgrade"))?;
            Ok(record)
        };
        let result = prepare();
        // After publication only the recovery worker may discard these files.
        if result.is_err() && pending(p).try_exists().is_ok_and(|exists| !exists) {
            slot::discard(p, &id);
        }
        result
    }

    fn begin(&self, p: &Paths, package: &Package<'_>, metadata: &[u8]) -> io::Result<()> {
        let next = storage::suffix(p.app(), ".upgrade");
        storage::copy(&recovery_task::worker(p), &next)?;
        verify(&next, &self.candidate)?;
        need(self.active()? && !legacy::active(p)?)?;
        service::desktop(p, true).map_err(step("Close previous client"))?;
        service::stop(p).map_err(step("Stop previous support service"))?;
        storage::replace(&next, p.app()).map_err(step("Replace client"))?;
        self.install(p, package, metadata)
            .map_err(step("Install desktop files"))
    }

    fn commit(&self, p: &Paths, package: &Package<'_>) -> io::Result<()> {
        let slot = self.slot()?;
        need(
            self.active()?
                && slot.image == package.pins[package::DESKTOP]
                && storage::hash(&p.product.join(BUILD))? == slot.metadata
                && registered_version(p)? == TRIAL,
        )?;
        let stamps = images(p, &self.candidate).map_err(step("Verify installed client"))?;
        scm::wait_broker(p).map_err(step("Check support service"))?;
        package
            .verify_files(&p.product)
            .map_err(step("Verify installed desktop"))?;
        standby::install(p, self, package).map_err(step("Install standby service"))?;
        links::switch(p, &self.id, false).map_err(step("Update shortcuts"))?;
        let last = previous(p);
        let old = previous_id(&last)?;
        need(self.active()?)?;
        storage::replace(&pending(p), &last)?;
        let _ = recovery_task::update(p, false);
        cache(p, &self.candidate, TRIAL, stamps);
        if let Some(old) = old
            && old != self.id
        {
            slot::discard(p, &old);
        }
        Ok(())
    }

    fn abort(&mut self, p: &Paths) -> io::Result<()> {
        self.abort = true;
        storage::write(&pending(p), self)?;
        // A boot and periodic trigger remain armed if immediate dispatch fails.
        let _ = recovery_task::update(p, true);
        Ok(())
    }
}

pub(super) fn upgrade(
    p: &Paths,
    package: &Package<'_>,
    exe: &Path,
    action: &str,
    owner: u32,
) -> io::Result<i32> {
    let held = rd_update_job::pin_file(exe)?;
    let hash = digest(&held)?;
    if action == "--installer-begin-upgrade" {
        let directory = exe.parent().ok_or(INVALID)?;
        let metadata = package
            .build(&directory.join("RemoteDebugger-InstallerBuild.json"), &hash)
            .map_err(step("Read installer manifest"))?;
        if service::standby(p).map_err(step("Check standby registration"))? {
            standby::restore_before_refresh(p, package)
                .map_err(step("Restore stable installation"))?;
        }
        let _lock = lock(p).map_err(step("Lock installation"))?;
        let mut guard = Guard::arm(p, package, owner, exe, hash, &metadata)?;
        if let Err(e) = guard.begin(p, package, &metadata) {
            guard.abort(p)?;
            return Err(e);
        }
    } else {
        let _lock = lock(p).map_err(step("Lock installation"))?;
        let mut guard = Guard::read(&pending(p))?;
        need(
            guard.owner == owner
                && legacy::process_start(owner)? == Some(guard.owner_start)
                && hash == guard.candidate,
        )?;
        match action {
            "--installer-commit-upgrade" => guard.commit(p, package)?,
            "--installer-abort-upgrade" => guard.abort(p)?,
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        }
    }
    Ok(0)
}

pub(super) fn restore(p: &Paths, package: &Package<'_>) -> io::Result<i32> {
    let _lock = lock(p).map_err(step("Lock installation"))?;
    if pending(p).try_exists()? || legacy::active(p)? {
        return Ok(4);
    }
    legacy::require_installer_idle(p)?;
    let mut guard = Guard::read(&previous(p))?;
    need(!guard.abort)?;
    guard.validate_recovery(p, package, false)?;
    recovery_task::register(p)?;
    guard.abort(p)?;
    Ok(0)
}

pub(super) fn recover(p: &Paths, package: &Package<'_>) -> io::Result<i32> {
    security::require_system()?;
    let _lock = lock(p).map_err(step("Lock installation"))?;
    let marker = pending(p);
    if !marker.try_exists()? {
        let _ = recovery_task::update(p, false);
        return Ok(0);
    }
    let mut guard = Guard::read(&marker)?;
    if guard.active()? {
        return Ok(0);
    }
    guard.abort = true;
    storage::write(&marker, &guard)?;
    let user = guard.validate_recovery(p, package, true)?;
    need(
        rd_update_job::version(user.config["serviceVersion"].as_str().ok_or(INVALID)?)? == STABLE,
    )?;
    standby::remove(p, &guard, package)?;
    service::stop(p)?;
    service::desktop(p, true)?;
    guard.remove(p, package)?;
    guard.restore_files(p, &user)?;
    service::configure(p, &user)?;
    service::start(p)?;
    crate::cli_platform::verify_service_pipe()?;
    cache(
        p,
        &guard.application,
        STABLE,
        images(p, &guard.application)?,
    );
    links::switch(p, &guard.id, true)?;
    let last = previous(p);
    if previous_id(&last)?.as_deref() == Some(guard.id.as_str()) {
        storage::remove(&last)?;
    }
    storage::replace(&marker, &p.support.join("rolled-back.json"))?;
    let _ = scm::refresh_receipt(p);
    if guard.relaunch {
        let _ = service::relaunch(p, &user);
    }
    let _ = recovery_task::update(p, false);
    slot::discard(p, &guard.id);
    Ok(0)
}
