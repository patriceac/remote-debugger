//! Windows local trial deployment. The signed executable supplies the assets,
//! while all installed paths are resolved from Windows known folders.
mod lifecycle;
mod links;
mod package;
mod recovery_task;
mod refresh;
mod slot;
mod standby;
mod transaction;
pub(crate) use lifecycle::{uninstall, user_cleanup};
pub(crate) use links::write_startup_link;
pub(crate) use refresh::refresh_worker;
pub(crate) use transaction::refresh_owned;

use crate::application::{Assets, PUBLISHER};
use package::{BUILD, DESKTOP, Package, TRAY};
use rd_local_api::trial;
use rd_update_job::{
    Product, SignedImageIdentity, digest, digest_id,
    journal::guid,
    legacy, pin_file,
    security::Registration,
    service::{self, trial as scm},
    storage::{self, Cache, Paths},
    verify_pinned, version,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::File,
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    ptr::null_mut,
};
use time::OffsetDateTime;
use windows_sys::Win32::{
    Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
    System::Threading::{GetCurrentProcess, OpenProcessToken},
    UI::Shell::FOLDERID_CommonStartup,
};

const STABLE: [u32; 4] = [0, 12, 6, 0];
const TRIAL: [u32; 4] = [0, 12, 7, 0];
const STABLE_UPDATER: [u32; 4] = [1, 1, 1, 0];
const TRIAL_UPDATER: [u32; 4] = [1, 2, 0, 0];
const INVALID: io::ErrorKind = io::ErrorKind::InvalidData;
const DENIED: io::ErrorKind = io::ErrorKind::PermissionDenied;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Slot {
    image: String,
    metadata: String,
    previous_metadata: Option<String>,
    previous_configuration: Option<String>,
    previous_receipt: Option<String>,
}

/// Compatible with existing signed local recovery records. A trial never
/// accepts a remote transaction as authority for installation or rollback.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Guard {
    id: String,
    transaction_id: Option<String>,
    owner: u32,
    owner_start: i64,
    #[serde(with = "time::serde::rfc3339")]
    deadline: OffsetDateTime,
    candidate: String,
    application: String,
    service: String,
    publisher: String,
    relaunch: bool,
    #[serde(default)]
    abort: bool,
    previous_updater: String,
    desktop: Option<Slot>,
}

impl Guard {
    fn read(path: &Path) -> io::Result<Self> {
        let value: Self = storage::decode(&storage::read(path, 65536)?)?;
        value.validate()?;
        Ok(value)
    }

    fn validate(&self) -> io::Result<()> {
        need(
            guid(&self.id)
                && self.transaction_id.is_none()
                && self.publisher == PUBLISHER
                && self.owner != 0
                && self.owner_start > 0
                && self.application == self.service
                && [&self.candidate, &self.application, &self.previous_updater]
                    .iter()
                    .all(|v| digest_id(v)),
        )?;
        if let Some(slot) = &self.desktop {
            need(
                [&slot.image, &slot.metadata].iter().all(|s| digest_id(s))
                    && slot.previous_configuration.as_deref().is_none_or(digest_id)
                    && slot.previous_metadata.as_deref().is_none_or(digest_id)
                    && slot.previous_receipt.as_deref().is_none_or(digest_id),
            )?;
        }
        Ok(())
    }

    fn slot(&self) -> io::Result<&Slot> {
        // A prior trial can use its own signed recovery worker to migrate.
        // This worker only restores slots with a pinned platform snapshot.
        self.desktop
            .as_ref()
            .filter(|slot| slot.previous_configuration.is_some())
            .ok_or_else(|| INVALID.into())
    }
}

fn need(valid: bool) -> io::Result<()> {
    valid.then_some(()).ok_or_else(|| INVALID.into())
}

fn same(a: &Path, b: &Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

fn unique_id() -> io::Result<String> {
    use rand_core::{OsRng, RngCore};
    let mut bytes = [0; 16];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| io::Error::other("Installer ID unavailable"))?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

pub(crate) fn elevated() -> io::Result<bool> {
    let mut raw = null_mut();
    let mut elevation = TOKEN_ELEVATION::default();
    // Query the process token, not any transient thread impersonation.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle::from_raw_handle(raw);
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of_val(&elevation) as u32,
            &mut 0,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(elevation.TokenIsElevated != 0)
}

fn verify(path: &Path, hash: &str) -> io::Result<File> {
    storage::safe(path)?;
    let held = pin_file(path)?;
    need(digest(&held)? == hash)?;
    verify_pinned(path, PUBLISHER)?;
    Ok(held)
}

fn startup_link() -> io::Result<PathBuf> {
    let path = crate::user_context::folder(&FOLDERID_CommonStartup)?.join("Remote Debugger.lnk");
    storage::safe(&path)?;
    Ok(path)
}

fn previous(p: &Paths) -> PathBuf {
    p.support.join("previous-update.json")
}

fn pending(p: &Paths) -> PathBuf {
    p.support.join("pending-update.json")
}

fn ready(p: &Paths) -> io::Result<bool> {
    Ok(trial::ready_for_trial()
        && !trial::setup_pending(&rd_local_api::user_root()?, &p.product)
        && !std::env::args_os().any(|a| a == "--update-transaction"))
}

fn bind_desktop(p: &Paths, assets: &Assets) -> io::Result<String> {
    let metadata = p.product.join(BUILD);
    match Guard::read(&previous(p)) {
        Ok(record) => {
            let slot = record.slot()?;
            need(
                !record.abort
                    && slot.image == package::launch_pin(assets, DESKTOP)?
                    && slot.metadata == storage::hash(&metadata)?,
            )?;
            let held = pin_file(p.app())?;
            let cached = Cache::load(p, PUBLISHER)
                .filter(|c| storage::stamp(&held).as_ref() == Some(&c.stamps[0]));
            let hash = match cached {
                Some(cache) => cache.release.sha256,
                None => digest(&held)?,
            };
            need(record.candidate == hash)?;
            Ok(slot.image.clone())
        }
        Err(e) if e.kind() == DENIED => {
            // Other desktop users cannot read the registered user's slot.
            // Re-establish every pin independently of public build metadata.
            let package = Package::load(assets)?;
            let held = pin_file(p.app())?;
            verify_pinned(p.app(), PUBLISHER)?;
            package.build(&metadata, &digest(&held)?)?;
            verify(&p.product.join(TRAY), &package.pins[TRAY])?;
            Ok(package.pins[DESKTOP].clone())
        }
        Err(e) => Err(e),
    }
}

pub(crate) fn binding(action: &str, assets: &Assets) -> io::Result<Value> {
    let p = Paths::system()?;
    let exe = std::env::current_exe()?;
    let installed = same(&exe, p.app()) || same(&exe, p.broker());
    let image = match action {
        "TrialReady" | "Recovery" => return Ok(Value::Bool(installed && ready(&p)?)),
        "TrayBinding" if installed => package::launch_pin(assets, TRAY)?,
        "DesktopBinding" if installed && ready(&p)? && service::standby(&p)? => {
            bind_desktop(&p, assets)?
        }
        "TrayBinding" | "DesktopBinding" => return Ok(Value::Null),
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    Ok(json!({"image":image,"publisher":PUBLISHER}))
}

fn registered_version(p: &Paths) -> io::Result<[u32; 4]> {
    let user = Registration::at(p, PUBLISHER, p.config())?;
    version(user.config["serviceVersion"].as_str().ok_or(INVALID)?)
}

pub(crate) fn updater_version(p: &Paths) -> io::Result<[u32; 4]> {
    let path = scm::updater_path(p);
    storage::safe(&path)?;
    let updater = SignedImageIdentity::inspect(&path, PUBLISHER)?;
    need(updater.original == "RemoteDebugger.Updater.dll")?;
    version(&updater.file_version)
}

fn desktop_idle(p: &Paths, guard: &Guard, partial: bool) -> io::Result<()> {
    need(!legacy::active(p)?)?;
    if let Some(slot) = &guard.desktop {
        let exe = p.product.join(DESKTOP);
        storage::safe(&exe)?;
        if partial && (!exe.try_exists()? || storage::hash(&exe)? != slot.image) {
            return Ok(());
        }
        let _held = verify(&exe, &slot.image)?;
        if service::workspace_running(p)? {
            return Err(io::ErrorKind::ResourceBusy.into());
        }
    }
    Ok(())
}

fn previous_trial(p: &Paths, package: &Package<'_>) -> io::Result<Guard> {
    let old = Guard::read(&previous(p))?;
    need(
        registered_version(p)? == TRIAL
            && !old.abort
            && !legacy::active(p)?
            && !pending(p).try_exists()?
            && !p.install.join("applying.json").try_exists()?,
    )?;
    verify(p.app(), &old.candidate)?;
    verify(p.broker(), &old.candidate)?;
    desktop_idle(p, &old, false)?;
    if let Some(slot) = &old.desktop {
        need(storage::hash(&p.product.join(BUILD))? == slot.metadata)?;
        package.codecs(&p.product)?;
    } else {
        package::require_empty(p)?;
    }
    Ok(old)
}

fn preflight(p: &Paths, package: &Package<'_>, exe: &Path) -> io::Result<i32> {
    let repeat = service::standby(p)?;
    if repeat {
        previous_trial(p, package)?;
    } else if registered_version(p)? != STABLE
        || legacy::active(p)?
        || pending(p).try_exists()?
        || p.install.join("applying.json").try_exists()?
        || !scm::registered_updater(p)?
        || startup_link()?.try_exists()?
    {
        return Ok(4);
    }
    package.staged(exe)?;
    verify(p.broker(), &storage::hash(p.app())?)?;
    if updater_version(p)?
        != if repeat {
            TRIAL_UPDATER
        } else {
            STABLE_UPDATER
        }
    {
        return Ok(5);
    }
    Ok(0)
}

pub(crate) fn setup(args: &[String], plan: &Value, assets: &Assets) -> io::Result<i32> {
    let p = Paths::system()?;
    let exe = std::env::current_exe()?;
    if !rd_local_api::machine_name()?.eq_ignore_ascii_case("PC-PATRICE") {
        return Ok(3);
    }
    let staged =
        !same(&exe, p.app()) && !same(&exe, p.broker()) && !same(&exe, &recovery_task::worker(&p));
    let route = plan["route"].as_str().ok_or(INVALID)?;
    let admin = elevated()?;
    let owner = match (route, args) {
        ("Preflight", [flag]) if flag == "--check-standby" && staged && !admin => None,
        ("Restore", [flag]) if flag == "--restore-standby" && same(&exe, p.app()) && admin => None,
        ("Recover", [flag])
            if flag == "--recover-update" && same(&exe, &recovery_task::worker(&p)) && admin =>
        {
            None
        }
        ("Upgrade", [flag, pid])
            if admin
                && staged
                && matches!(
                    flag.as_str(),
                    "--installer-begin-upgrade"
                        | "--installer-commit-upgrade"
                        | "--installer-abort-upgrade"
                ) =>
        {
            let Some(number) = pid
                .trim()
                .parse::<i32>()
                .ok()
                .filter(|n| *n > 0 && plan["pid"] == *n)
            else {
                return Ok(3);
            };
            Some(number as u32)
        }
        _ => return Ok(3),
    };
    storage::safe(&exe)?;
    let _hold = pin_file(&exe)?;
    let host = Product::inspect(&exe, PUBLISHER)?;
    if !host.standby || version(&host.version)? != TRIAL {
        return Ok(8);
    }
    let package = Package::load(assets)?;
    let result = match route {
        "Preflight" => preflight(&p, &package, &exe),
        "Upgrade" => transaction::upgrade(&p, &package, &exe, &args[0], owner.ok_or(INVALID)?),
        "Restore" => transaction::restore(&p, &package),
        "Recover" => transaction::recover(&p, &package),
        _ => return Ok(3),
    };
    if let Err(error) = &result
        && admin
    {
        let name = match route {
            "Restore" => "restore-standby-error.txt",
            "Recover" => "upgrade-recovery-error.txt",
            _ => "upgrade-guard-error.txt",
        };
        let _ = storage::save(&p.state.join(name), error.to_string().as_bytes());
    }
    match result {
        Err(e) if e.kind() == io::ErrorKind::ResourceBusy => Ok(9),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_checks_the_candidate_as_the_original_user_before_committing() {
        let setup = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../installer/RemoteDebugger.iss"
        ));
        for required in [
            "PrivilegesRequired=admin",
            r"DefaultDirName={autopf}\RemoteDebugger",
            "CloseApplications=no",
            "LanguageDetectionMethod=uilanguage",
            "UsePreviousTasks=no",
            "RunInstallerHelper('--installer-abort-upgrade ' + IntToStr(GetCurrentProcessId()))",
            r#"Source: "{#ReleaseDir}\RemoteDebugger.exe"; DestName: "RemoteDebugger-InstallerHelper.exe""#,
        ] {
            assert!(
                setup.contains(required),
                "missing installer contract {required}"
            );
        }
        let mut tail = setup;
        for step in [
            "--installer-begin-upgrade ' + IntToStr(GetCurrentProcessId())",
            "UpgradePending := True",
            "if CurStep = ssPostInstall then",
            "if UpgradePending then",
            "--support-refresh",
            "--installer-check-upgrade",
            "ExecAsOriginalUser(",
            "if ResultCode <> 0 then",
            r"ExecAsOriginalUser(ExpandConstant('{app}\RemoteDebugger.Desktop.exe')",
            "cli verify-desktop-candidate",
            "--installer-commit-upgrade ' + IntToStr(GetCurrentProcessId())",
            "UpgradePending := False",
            "--installer-repair-lan",
            "PostInstallIncomplete := False",
        ] {
            tail = tail
                .split_once(step)
                .unwrap_or_else(|| panic!("missing or out-of-order {step}"))
                .1;
        }
        let role = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../installer/ControllerMode.iss"
        ));
        assert!(role.contains("Flags: unchecked; Check: not WizardSilent"));
        assert!(role.contains("ExecAsOriginalUser(ControllerApp()"));
        assert!(!role.contains("Exec("));
    }

    #[test]
    fn native_guard_round_trips_existing_records_and_rejects_foreign_slots() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pending-update.json");
        let hash = "A".repeat(64);
        let old = json!({"id":"a".repeat(32),"transactionId":null,"owner":140,"ownerStart":651212300000000000_i64,
            "deadline":"2026-12-30T09:18:45.1234567+01:00","candidate":hash,
            "application":hash,"service":hash,"publisher":PUBLISHER,"relaunch":true,
            "abort":false,"previousUpdater":hash,
            "desktop":{"image":hash,"metadata":hash,"previousMetadata":null,
                "previousConfiguration":hash,"previousReceipt":null}});
        storage::write(&path, &old).unwrap();
        let guard = Guard::read(&path).unwrap();
        let earlier = guard.deadline - time::Duration::seconds(1);
        assert!(
            guard
                .active_at(earlier, |_| Ok(Some(guard.owner_start)))
                .unwrap()
        );
        assert!(
            !guard
                .active_at(earlier, |_| Ok(Some(guard.owner_start + 1)))
                .unwrap()
        );
        assert!(!guard.active_at(earlier, |_| Ok(None)).unwrap());
        assert!(!guard.active_at(guard.deadline, |_| unreachable!()).unwrap());
        storage::write(&path, &guard).unwrap();
        assert_eq!(Guard::read(&path).unwrap().deadline, guard.deadline);
        let mut stable = old.clone();
        stable["desktop"]
            .as_object_mut()
            .unwrap()
            .remove("previousConfiguration");
        storage::write(&path, &stable).unwrap();
        assert!(Guard::read(&path).unwrap().slot().is_err());
        stable["previousUpdater"] = Value::Null;
        stable["desktop"] = Value::Null;
        storage::write(&path, &stable).unwrap();
        assert_eq!(transaction::previous_id(&path).unwrap(), Some(guard.id));
        assert!(Guard::read(&path).is_err());
        stable["id"] = "../foreign".into();
        storage::write(&path, &stable).unwrap();
        assert!(transaction::previous_id(&path).is_err());
        for (field, value) in [
            ("id", json!("../other")),
            ("publisher", json!(hash)),
            ("transactionId", json!("a".repeat(32))),
            ("previousUpdater", json!("bad")),
            ("ownerStart", json!(0)),
        ] {
            let mut record = old.clone();
            record[field] = value;
            storage::write(&path, &record).unwrap();
            assert!(Guard::read(&path).is_err());
        }
    }
}
