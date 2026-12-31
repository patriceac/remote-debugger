//! Local setup actions. The installer and the interactive provisioner have
//! distinct entry points but publish the same signed application and receipt.
use super::{Application, PUBLISHER};
use crate::{cli_platform, deployment, firewall, host_launch, user_context};
use rd_update_job::{
    Product, durable, legacy, pin_file,
    security::{self, Registration},
    service,
    storage::{self, Paths},
};
use serde_json::{Value, json};
use std::{fs::File, io, path::Path};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use windows_sys::Win32::UI::Shell::FOLDERID_Startup;

const DENIED: io::ErrorKind = io::ErrorKind::PermissionDenied;

fn trusted(path: &Path) -> io::Result<File> {
    durable::safe(path)?;
    let held = pin_file(path)?;
    if !Product::inspect(path, PUBLISHER)?.standby {
        return Err(DENIED.into());
    }
    Ok(held)
}

fn elevated_image(paths: &Paths) -> io::Result<File> {
    if !deployment::elevated()?
        || !host_launch::application_path(&paths.product)
        || !rd_local_api::machine_name()?.eq_ignore_ascii_case("PC-PATRICE")
    {
        return Err(DENIED.into());
    }
    trusted(paths.app())
}

fn install_copy(source: &Path, target: &Path) -> io::Result<()> {
    let candidate = durable::suffix(target, ".installer.new");
    storage::copy(source, &candidate)?;
    let result = (|| {
        if storage::hash(&candidate)? != storage::hash(source)? {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Product::inspect(&candidate, PUBLISHER)?;
        security::replace(&candidate, target, None)
    })();
    if result.is_err() {
        let _ = durable::remove(&candidate);
    }
    result
}

fn publish(paths: &Paths, registration: &Registration, guarded: bool) -> io::Result<()> {
    registration.restore(paths)?;
    service::configure(paths, registration)?;
    service::start(paths)?;
    // An alternate administrator approving Inno Setup is not the registered
    // user. The installer probes the pipe as the original user before commit.
    let caller = security::current_user()?;
    if !guarded || caller == "S-1-5-18" || caller == registration.sid {
        cli_platform::verify_service_pipe()?;
    } else {
        service::trial::wait_broker(paths)?;
    }
    let receipt = paths.state.join("provisioning-receipt.json");
    let staged = durable::suffix(&receipt, ".new");
    durable::write(
        &staged,
        &json!({
            "provisioned":true, "managedApplicationPath":paths.app(),
            "serviceExecutablePath":paths.broker(), "publisherThumbprint":PUBLISHER,
            "registeredUserSid":registration.sid, "serviceStartMode":"auto",
            "provisionedUtc":registration.config["provisionedUtc"]
        }),
    )?;
    security::replace(&staged, &receipt, Some(&registration.sid))
}

pub(crate) fn provision(user_sid: &str) -> io::Result<i32> {
    let paths = Paths::system()?;
    let source = std::env::current_exe()?;
    if !deployment::elevated()? || !rd_local_api::machine_name()?.eq_ignore_ascii_case("PC-PATRICE")
    {
        return Err(DENIED.into());
    }
    let _image = trusted(&source)?;
    if paths.config().try_exists()? {
        // Refresh may repair the existing installation. Changing its registered
        // user requires a separate explicit uninstall and enrollment.
        let prior = Registration::at(&paths, PUBLISHER, paths.config())?;
        if prior.sid != user_sid || !host_launch::application_path(&paths.product) {
            return Err(DENIED.into());
        }
        return refresh();
    }
    let now = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(io::Error::other)?;
    let registration = Registration {
        config: json!({"protocolVersion":1,"registeredApplicationPath":paths.app(),
            "registeredUserSid":user_sid,"publisherThumbprint":PUBLISHER,"provisionedUtc":now,
            "serviceVersion":concat!(env!("CARGO_PKG_VERSION"),".0")}),
        sid: user_sid.to_owned(),
    };
    security::directory(&paths.product, Some(user_sid))?;
    let _lock = durable::update_lock(&paths.product)?;
    legacy::require_installer_idle(&paths)?;
    if paths.config().try_exists()? || paths.broker().try_exists()? || service::running(&paths)? {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    security::directory(paths.state.parent().ok_or(DENIED)?, Some(user_sid))?;
    security::secure_directory(&paths.state, Some(user_sid))?;
    security::secure_directory(&paths.transactions(), None)?;
    security::secure_directory(&paths.product, Some(user_sid))?;
    security::secure_directory(&paths.support, Some(user_sid))?;
    if !host_launch::application_path(&paths.product) {
        if paths.app().try_exists()? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        install_copy(&source, paths.app())?;
    }
    install_copy(&source, paths.broker())?;
    publish(&paths, &registration, false)?;
    Ok(0)
}

pub(crate) fn refresh() -> io::Result<i32> {
    let paths = Paths::system()?;
    let _app = elevated_image(&paths)?;
    if !paths.config().try_exists()? {
        return Ok(0);
    }
    deployment::refresh_owned(&paths, |guarded| {
        let prior = Registration::at(&paths, PUBLISHER, paths.config())?;
        let mut next = Registration {
            sid: prior.sid.clone(),
            config: prior.config.clone(),
        };
        next.config["serviceVersion"] = concat!(env!("CARGO_PKG_VERSION"), ".0").into();
        let replace = || {
            service::stop(&paths)?;
            install_copy(paths.app(), paths.broker())?;
            publish(&paths, &next, guarded)
        };
        // The installer already holds a complete authenticated rollback set.
        // Its previous broker can be the original, non-standby product.
        if guarded {
            Product::inspect(paths.broker(), PUBLISHER)?;
            return replace();
        }
        let backup = durable::suffix(paths.broker(), ".refresh-backup");
        if backup.try_exists()? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let existing = trusted(paths.broker())?;
        let previous = service::running(&paths)?;
        storage::copy(paths.broker(), &backup)?;
        let saved = trusted(&backup)?;
        if rd_update_job::digest(&existing)? != rd_update_job::digest(&saved)? {
            return Err(io::ErrorKind::InvalidData.into());
        }
        drop(existing);
        let result = replace();
        if result.is_err() {
            service::stop(&paths)?;
            install_copy(&backup, paths.broker())?;
            prior.restore(&paths)?;
            service::configure(&paths, &prior)?;
            if previous {
                service::start(&paths)?;
            }
        }
        drop(saved);
        durable::remove(&backup)?;
        result
    })?;
    Ok(0)
}

impl Application<'_> {
    pub(super) fn setup(&self, plan: &Value) -> io::Result<i32> {
        let p = &self.paths;
        match plan["route"].as_str() {
            Some("CheckUpgrade") => {
                if !host_launch::application_path(&p.product)
                    || !p.support.join("pending-update.json").try_exists()?
                {
                    return Ok(3);
                }
                cli_platform::check_upgrade(&self.root, self.args.get(1).map(String::as_str))
            }
            Some("UserStartup") if host_launch::application_path(&p.product) => {
                let _app = trusted(p.app())?;
                let folder = user_context::folder(&FOLDERID_Startup)?;
                deployment::write_startup_link(&folder.join("Remote Debugger.lnk"), p.app())?;
                Ok(0)
            }
            Some("Refresh") => refresh(),
            Some("RefreshLaunch" | "RefreshWorker") => {
                let _app = elevated_image(p)?;
                deployment::refresh_worker(p, self.args)
            }
            Some("RepairLan") if self.args == ["--installer-repair-lan"] => {
                let _app = elevated_image(p)?;
                let _lock = durable::update_lock(&p.product)?;
                legacy::require_installer_idle(p)?;
                if !service::standby(p)? {
                    return Err(DENIED.into());
                }
                let hash = rd_update_job::digest((self.assets)("RemoteDebugger.Standby.exe")?)?;
                firewall::migrate(p, &hash)?;
                Ok(0)
            }
            Some("UserCleanup")
                if host_launch::application_path(&p.product) && !deployment::elevated()? =>
            {
                let _app = trusted(p.app())?;
                deployment::user_cleanup(p)
            }
            Some("Uninstall") => {
                let _app = elevated_image(p)?;
                deployment::uninstall(p, self.assets)
            }
            Some("Provision" | "ProvisionRequest" | "EnsureSupport") => {
                cli_platform::installer_request(self.args)
            }
            Some("Shutdown") => {
                let _app = elevated_image(p)?;
                let _lock = durable::update_lock(&p.product)?;
                legacy::require_installer_idle(p)?;
                service::close_tray(p)?;
                service::desktop(p, true)?;
                service::stop(p)?;
                Ok(0)
            }
            _ => deployment::setup(self.args, plan, self.assets),
        }
    }
}
