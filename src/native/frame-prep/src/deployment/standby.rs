//! The private trial replaces only the verified original 0.12.6 installation.
//! A refresh must first restore the stable release using its own signed worker.
use super::{
    Guard, INVALID, PUBLISHER, Package, Paths, STABLE, STABLE_UPDATER, TRAY, legacy, links, need,
    package::{JOB, STANDBY, UPDATER},
    pending, previous_trial, registered_version, scm, service, slot, startup_link, storage,
    updater_version, verify, write_startup_link,
};
use rd_update_job::security;
use serde_json::Value;
use std::{
    io,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

fn sidecars(p: &Paths) -> [(&'static str, PathBuf); 3] {
    [
        (STANDBY, scm::receiver_path(p)),
        (TRAY, p.product.join(TRAY)),
        (JOB, p.install.join(JOB)),
    ]
}

pub(super) fn restore_before_refresh(p: &Paths, package: &Package<'_>) -> io::Result<()> {
    let old = previous_trial(p, package)?;
    let mut child = {
        let _hold = verify(p.app(), &old.candidate)?;
        Command::new(p.app())
            .current_dir(&p.product)
            .arg("--restore-standby")
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(result) = child.try_wait()? {
            if result.code() == Some(9) {
                return Err(io::ErrorKind::ResourceBusy.into());
            }
            need(result.success())?;
            break;
        }
        wait(deadline)?;
    }
    let deadline = Instant::now() + Duration::from_secs(180);
    while pending(p).try_exists()? {
        wait(deadline)?;
    }
    verify(p.app(), &old.application)?;
    verify(p.broker(), &old.service)?;
    verify(&scm::updater_path(p), &old.previous_updater)?;
    Ok(())
}

pub(super) fn require_stable(p: &Paths) -> io::Result<()> {
    need(
        registered_version(p)? == STABLE
            && !legacy::active(p)?
            && p.install.join("ready.json").is_file()
            && p.install.join("enrolled.txt").is_file()
            && scm::updater_running(p)?
            && updater_version(p)? == STABLE_UPDATER
            && scm::receiver_absent()?
            && !startup_link()?.try_exists()?,
    )?;
    for (_, path) in sidecars(p) {
        storage::safe(&path)?;
        need(!path.try_exists()?)?;
    }
    storage::safe(&scm::updater_path(p))
}

fn wait(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(io::ErrorKind::TimedOut.into());
    }
    thread::sleep(Duration::from_millis(150));
    Ok(())
}

fn wait_ready(p: &Paths, deadline: Instant) -> io::Result<()> {
    let status = p.state.join("standby.json");
    loop {
        if let Some(document) = storage::optional::<Value>(&status)? {
            let pid = document["pid"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or(INVALID)?;
            scm::verify_receiver(p, pid)?;
            need(document["version"] == "0.12.7")?;
            match document["state"].as_str() {
                Some("ready" | "disabled" | "revoked") => return Ok(()),
                Some("invalid" | "unsupported") => return Err(INVALID.into()),
                _ => (),
            }
        }
        wait(deadline)?;
    }
}

fn extract(package: &Package<'_>, name: &str, path: &Path) -> io::Result<()> {
    storage::save(path, (package.assets)(name)?)?;
    package.sidecar(path, name)
}

pub(super) fn install(p: &Paths, guard: &Guard, package: &Package<'_>) -> io::Result<()> {
    let updater = scm::updater_path(p);
    need(
        !legacy::active(p)?
            && scm::registered_updater(p)?
            && storage::hash(&updater)? == guard.previous_updater,
    )?;
    for (name, path) in sidecars(p) {
        let part = storage::suffix(&path, ".new");
        extract(package, name, &part)?;
        if name == TRAY {
            security::permit_interactive(&part, true)?;
        }
        links::publish_new(&part, &path)?;
    }
    extract(package, UPDATER, &storage::suffix(&updater, ".new"))?;
    scm::swap_updater(p, &package.pins[UPDATER], PUBLISHER)?;
    scm::install_receiver(p, PUBLISHER, &package.pins[STANDBY])?;
    let deadline = Instant::now() + Duration::from_secs(90);
    crate::firewall::ensure(&scm::receiver_path(p))?;
    wait_ready(p, deadline)?;
    write_startup_link(&startup_link()?, &p.product.join(TRAY))?;
    scm::verify_registrations(p)?;
    for (name, path) in sidecars(p).into_iter().chain([(UPDATER, updater)]) {
        verify(&path, &package.pins[name])?;
    }
    links::check_startup(p)
}

pub(super) fn remove(p: &Paths, guard: &Guard, package: &Package<'_>) -> io::Result<()> {
    need(!legacy::active(p)?)?;
    links::remove_startup(p)?;
    scm::remove_receiver(p)?;
    guard.restore_updater(p)?;
    crate::firewall::ensure(p.app())?;
    service::close_tray(p)?;
    let until = Instant::now() + Duration::from_secs(5);
    for (name, path) in sidecars(p) {
        slot::remove_owned(&path, &package.pins[name], until)?;
        slot::remove_owned(&storage::suffix(&path, ".new"), &package.pins[name], until)?;
    }
    storage::remove(&p.state.join("standby.json"))
}
