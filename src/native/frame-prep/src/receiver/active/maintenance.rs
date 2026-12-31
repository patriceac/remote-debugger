//! Existing authenticated, read-only installation observations. Neither an
//! update snapshot nor a status request may start a service or create a lease.
use crate::{
    cli_platform::{broker_query, live_status, running_image, update_pending},
    deployment,
    diagnostics::adapters,
    user_context,
};
use rd_update_job::{
    DEBUGGER_PUBLISHER, Product, digest, digest_id, durable, pin_file, security::Registration,
    service::trial, storage::Paths, version,
};
use serde_json::{Value, json};
use std::{io, path::Path};

const DENIED: io::ErrorKind = io::ErrorKind::PermissionDenied;
const INVALID: io::ErrorKind = io::ErrorKind::InvalidInput;
const REQUIRED: &str = "An administrator must be signed in and unlocked on the receiving PC.";

fn check(root: &Path, current: &dyn Fn() -> bool) -> io::Result<String> {
    if !current() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    durable::safe(root)?;
    if !rd_local_api::trial::active_user() {
        return Err(DENIED.into());
    }
    user_context::standard_sid().ok_or(DENIED.into())
}

fn registered(paths: &Paths, sid: &str) -> io::Result<String> {
    let agent = std::env::current_exe()?;
    if !agent
        .as_os_str()
        .eq_ignore_ascii_case(paths.app().as_os_str())
    {
        return Err(DENIED.into());
    }
    let registration = Registration::at(paths, DEBUGGER_PUBLISHER, paths.config())?;
    if registration.sid != sid {
        return Err(DENIED.into());
    }
    durable::safe(paths.broker())?;
    let installed = Product::inspect(paths.broker(), DEBUGGER_PUBLISHER)?;
    let configured = registration.config["serviceVersion"]
        .as_str()
        .ok_or(INVALID)?;
    if version(configured)? != version(&installed.version)? {
        return Err(DENIED.into());
    }
    Ok(installed.version)
}

fn receipt(value: &Value, updater: [u32; 4]) -> bool {
    value["sha256"].as_str().is_some_and(digest_id)
        && value["version"]
            .as_str()
            .is_some_and(|s| version(s).is_ok())
        && value["updaterVersion"]
            .as_str()
            .and_then(|s| version(s).ok())
            == Some(updater)
}

fn independent(paths: &Paths) -> io::Result<bool> {
    let bytes = durable::read(&paths.install.join("ready.json"), 16384)?;
    let value: Value = durable::decode(&bytes)?;
    Ok(!paths.install.join("removing").try_exists()?
        && trial::registered_updater(paths)?
        && receipt(&value, deployment::updater_version(paths)?))
}

/// The caller authenticates the admin nonce and private access ticket first.
pub(super) fn snapshot(root: &Path, current: impl Fn() -> bool) -> io::Result<Value> {
    let sid = check(root, &current)?;
    let agent = running_image()?;
    let paths = Paths::system()?;
    let service = registered(&paths, &sid).ok();
    let installed = std::env::current_exe()?
        .as_os_str()
        .eq_ignore_ascii_case(paths.app().as_os_str());
    let independent = installed && independent(&paths).unwrap_or(false);
    check(root, &current)?;
    let adapters = match adapters::wake(&current) {
        Ok(mut data) => data["wakeAdapters"].take(),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
        Err(_) => json!([]),
    };
    check(root, &current)?;
    Ok(
        json!({"agent":agent,"serviceVersion":service,"independentUpdater":independent,"wakeAdapters":adapters}),
    )
}

fn installation_status(admin: bool, available: bool, provisioned: bool) -> Value {
    let message = if !admin {
        REQUIRED
    } else if available {
        "Remote Debugger verification is available. Remote commands are disabled."
    } else {
        "The installed support service is unavailable."
    };
    json!({"active":false,"brokerAvailable":available,"requiresProvisioning":admin && !provisioned,
        "message":message,"leaseId":null,"inputReady":false})
}

fn verified_status(paths: &Paths, sid: &str, current: &dyn Fn() -> bool) -> io::Result<Value> {
    let installed = registered(paths, sid)?;
    let data = broker_query("platform.status", &|| !current())?;
    if data["protocolVersion"] != 1
        || data["identityVerified"] != true
        || data["publisherThumbprint"] != DEBUGGER_PUBLISHER
        || !data["registeredApplicationPath"].as_str().is_some_and(|s| {
            Path::new(s)
                .as_os_str()
                .eq_ignore_ascii_case(paths.app().as_os_str())
        })
        || data["serviceVersion"]
            .as_str()
            .and_then(|s| version(s).ok())
            != Some(version(&installed)?)
    {
        return Err(DENIED.into());
    }
    live_status(Ok(data))
}

fn confirm_request(op: &str, args: &Value, binary: &str) -> io::Result<()> {
    let fields = args.as_object().ok_or(INVALID)?;
    if !digest_id(binary) {
        return Err(INVALID.into());
    }
    match op {
        "platform.ensureCurrent" if fields.is_empty() => Ok(()),
        "update.confirm" if fields.len() == 1 && fields.contains_key("sha256") => {
            if args["sha256"] == binary {
                Ok(())
            } else {
                Err(io::ErrorKind::InvalidData.into())
            }
        }
        // This build cannot stage a replacement, accept tickets or confirm a trial.
        "update.confirm"
            if fields.contains_key("transactionId") || fields.contains_key("ticket") =>
        {
            Err(io::ErrorKind::Unsupported.into())
        }
        _ => Err(INVALID.into()),
    }
}

fn protected_update(error: io::Error) -> io::Error {
    match error.kind() {
        io::ErrorKind::Interrupted | io::ErrorKind::PermissionDenied => error,
        _ => io::ErrorKind::Unsupported.into(),
    }
}

/// Acknowledging a match never arms an update or changes a service. Hold all
/// three installed files against replacement throughout the comparison.
pub(super) fn confirm(
    root: &Path,
    op: &str,
    args: &Value,
    controller_binary: &str,
    current: impl Fn() -> bool,
) -> io::Result<Value> {
    let sid = check(root, &current)?;
    confirm_request(op, args, controller_binary)?;
    let paths = Paths::system()?;
    if update_pending(&paths)? {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let _application = pin_file(paths.app()).map_err(protected_update)?;
    let broker = pin_file(paths.broker()).map_err(protected_update)?;
    let _registration = pin_file(paths.config()).map_err(protected_update)?;
    let image = running_image()?;
    if image["sha256"] != controller_binary || digest(&broker)? != controller_binary {
        return Err(io::ErrorKind::InvalidData.into());
    }
    check(root, &current)?;
    let status = verified_status(&paths, &sid, &current).map_err(protected_update)?;
    if status["serviceVersion"]
        .as_str()
        .and_then(|v| version(v).ok())
        != image["fileVersion"].as_str().and_then(|v| version(v).ok())
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let transaction = broker_query("update.status", &|| !current()).map_err(protected_update)?;
    check(root, &current)?;
    if transaction["state"] != "Idle" || transaction["active"] != false || update_pending(&paths)? {
        return Err(io::ErrorKind::Unsupported.into());
    }
    if op == "platform.ensureCurrent" {
        Ok(status)
    } else {
        Ok(json!({"confirmed":true,"actualRunningSha256":controller_binary,"running":image}))
    }
}

fn full_snapshot(root: &Path, current: &dyn Fn() -> bool, short: bool) -> io::Result<Value> {
    let mut data = snapshot(root, current)?;
    if short {
        return Ok(data);
    }
    let transaction = if data["serviceVersion"].is_string() {
        broker_query("update.status", &|| !current()).ok()
    } else {
        None
    };
    let available = transaction.is_some();
    let provisioned = available || Paths::system()?.config().try_exists()?;
    let agent = &data["agent"];
    let platform = json!({"availability":if available{"Ready"}else{"Unavailable"},
        "provisioned":provisioned,"available":available,"identityVerified":available,
        "firewallReady":false,"requiresAdministratorConsent":!provisioned,
        "message":if available{"Privileged update service is ready."}else{"The installed update service is unavailable."},
        "registeredApplicationPath":available.then_some(&agent["path"]),
        "publisherThumbprint":available.then_some(&agent["signerThumbprint"]),
        "serviceVersion":null,"interactiveInputAvailable":false});
    data["actualRunningSha256"] = agent["sha256"].clone();
    data["platform"] = platform;
    data["transaction"] = transaction.unwrap_or(Value::Null);
    data["signedOut"] = false.into();
    data["requiresUpdateAdmin"] = true.into();
    data["controllerSynchronized"] = false.into();
    Ok(data)
}

fn version_only(op: &str, args: &Value) -> io::Result<bool> {
    let fields = args.as_object().ok_or(INVALID)?;
    if fields.is_empty() {
        return Ok(false);
    }
    if op == "update.snapshot" && fields.len() == 1 {
        return args["versionOnly"].as_bool().ok_or(INVALID.into());
    }
    Err(INVALID.into())
}

pub(super) fn read(
    root: &Path,
    op: &str,
    args: &Value,
    current: impl Fn() -> bool,
) -> io::Result<Value> {
    let short = version_only(op, args)?;
    let sid = check(root, &current)?;
    let result = match op {
        "update.snapshot" => full_snapshot(root, &current, short)?,
        "maintenance.status" => {
            let paths = Paths::system()?;
            let admin = rd_support_service::interactive_admin();
            let available = admin && verified_status(&paths, &sid, &current).is_ok();
            installation_status(admin, available, paths.config().try_exists()?)
        }
        "maintenance.verifyRD" => {
            // The grant owner also checks current private controller access.
            if !rd_support_service::interactive_admin()
                || rd_controller::Controller::network_settings(root)?.is_none()
                || registered(&Paths::system()?, &sid).is_err()
            {
                return Err(DENIED.into());
            }
            let verified = broker_query("maintenance.verifyRD", &|| !current())?;
            if !rd_support_service::interactive_admin()
                || verified["verified"] != true
                || verified["launchAccessChecked"] == true
            {
                return Err(DENIED.into());
            }
            json!({"verified":true,"launchAccessChecked":false})
        }
        _ => return Err(io::ErrorKind::Unsupported.into()),
    };
    check(root, &current)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_release_confirmation_never_accepts_a_transfer_or_replacement() {
        let hash = "C".repeat(64);
        assert!(confirm_request("update.confirm", &json!({"sha256":hash}), &hash).is_ok());
        assert!(confirm_request("platform.ensureCurrent", &json!({}), &hash).is_ok());
        assert_eq!(
            confirm_request("update.confirm", &json!({"sha256":"D".repeat(64)}), &hash)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            confirm_request(
                "update.confirm",
                &json!({"sha256":hash,"transactionId":"x"}),
                &hash
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::Unsupported
        );
        assert!(confirm_request("platform.ensureCurrent", &json!({"path":"x"}), &hash).is_err());
        assert!(confirm_request("update.stage", &json!({}), &hash).is_err());
    }
    #[test]
    fn maintenance_never_accepts_paths_or_opens_a_lease() {
        assert!(!version_only("maintenance.verifyRD", &json!({})).unwrap());
        assert!(version_only("maintenance.verifyRD", &json!({"path":"somewhere"})).is_err());
        assert!(version_only("maintenance.status", &json!({"versionOnly":false})).is_err());
        assert!(version_only("update.snapshot", &json!({"versionOnly":true})).unwrap());
        assert!(version_only("update.snapshot", &json!({"versionOnly":"yes"})).is_err());
        let ordinary = installation_status(false, false, true);
        assert!(
            ordinary["active"] == false
                && ordinary["inputReady"] == false
                && ordinary["leaseId"].is_null()
        );
        let current = installation_status(true, true, true);
        assert!(current["active"] == false && current["brokerAvailable"] == true);
        assert_eq!(current["inputReady"], false);
        assert!(snapshot(Path::new("."), || false).is_err());
        assert!(broker_query("maintenance.repairRD", &|| false).is_err());
    }
    #[test]
    fn receipt_is_bound_to_the_registered_signed_updater() {
        let value = json!({"version":"0.12.7.0","updaterVersion":"1.2.0","sha256":"A".repeat(64)});
        assert!(receipt(&value, [1, 2, 0, 0]));
        assert!(!receipt(&value, [1, 2, 0, 1]));
        assert!(!receipt(&Value::Null, [1, 2, 0, 0]));
    }
}
