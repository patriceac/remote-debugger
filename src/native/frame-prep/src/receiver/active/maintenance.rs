//! Existing authenticated, read-only installation observations. Neither an
//! update snapshot nor a status request may start a service or create a lease.
mod update;

use crate::{
    cli_platform::{broker_query, live_status, running_image, update_pending},
    diagnostics::adapters,
    user_context,
};
use rd_update_job::{
    DEBUGGER_PUBLISHER, Product, digest, digest_id, durable, journal::guid, pin_file,
    security::Registration, storage::Paths, version,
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

/// The caller authenticates the admin nonce and private access ticket first.
pub(super) fn snapshot(
    root: &Path,
    version_only: bool,
    current: impl Fn() -> bool,
) -> io::Result<Value> {
    read(
        root,
        "update.snapshot",
        &json!({"versionOnly":version_only}),
        None,
        current,
    )
}

// A heartbeat can report the initial maintenance state without opening a
// broker pipe. Only an explicit status request has a verified availability.
pub(super) fn installation_status(
    admin: bool,
    available: Option<bool>,
    provisioned: bool,
) -> Value {
    let message = if !admin {
        REQUIRED
    } else if available != Some(false) {
        "Remote Debugger service maintenance has not started."
    } else {
        "The installed support service is unavailable."
    };
    json!({"active":false,"brokerAvailable":available == Some(true),"requiresProvisioning":admin && !provisioned,
        "message":message,"leaseId":null,"inputReady":admin})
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

fn updates(root: &Path, sid: &str, short: bool, current: &dyn Fn() -> bool) -> io::Result<Value> {
    let agent = running_image()?;
    let paths = Paths::system()?;
    let service = registered(&paths, sid).ok();
    let independent = service.is_some() && update::independent(&paths).unwrap_or(false);
    if check(root, current)? != sid {
        return Err(DENIED.into());
    }
    let adapters = match adapters::wake(current) {
        Ok(mut data) => data["wakeAdapters"].take(),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
        Err(_) => json!([]),
    };
    let mut data = json!({"agent":agent,"serviceVersion":service,
        "independentUpdater":independent,"wakeAdapters":adapters});
    if short {
        return Ok(data);
    }
    let transaction = if service.is_some() {
        match broker_query("update.status", &|| !current()) {
            // The original broker sent only active=false when it had no transaction.
            Ok(v) if v["active"] == false && v["state"] == "Idle" => Some(json!({"active":false})),
            Ok(v) if v["active"].is_boolean() => Some(v),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
            _ => None,
        }
    } else {
        None
    };
    data["actualRunningSha256"] = agent["sha256"].clone();
    data["platform"] =
        update::platform(&agent, transaction.is_some(), paths.config().try_exists()?);
    data["transaction"] = transaction.unwrap_or(Value::Null);
    data["signedOut"] = false.into();
    data["requiresUpdateAdmin"] = true.into();
    data["controllerSynchronized"] = false.into();
    Ok(data)
}

fn version_only(op: &str, args: &Value) -> io::Result<bool> {
    let fields = args.as_object().ok_or(INVALID)?;
    if op == "update.snapshot" {
        return Ok(args["versionOnly"] == true);
    }
    if fields.is_empty() || op == "update.status" {
        return Ok(false);
    }
    Err(INVALID.into())
}

/// Preserve the old transfer reply without exposing a local filename or
/// propagating an arbitrary exception from the filesystem.
pub(super) fn status_error(error: &io::Error) -> Option<(&'static str, &'static str)> {
    let message = match error.kind() {
        io::ErrorKind::Interrupted | io::ErrorKind::TimedOut => return None,
        io::ErrorKind::PermissionDenied => {
            return Some(("update_trust_rejected", "Update transfer access denied."));
        }
        io::ErrorKind::InvalidInput => "Update transaction id must be a UUID in N format.",
        io::ErrorKind::NotFound => "No update transfer matches this transaction.",
        _ => "Update transfer metadata is invalid.",
    };
    Some(("update_failed", message))
}

pub(super) fn read(
    root: &Path,
    op: &str,
    args: &Value,
    controller_binary: Option<&str>,
    current: impl Fn() -> bool,
) -> io::Result<Value> {
    let sid = check(root, &current)?;
    let short = version_only(op, args)?;
    let result = match op {
        "update.snapshot" => updates(root, &sid, short, &current)?,
        "update.status" => update::progress(root, args, controller_binary.ok_or(DENIED)?)?,
        "maintenance.status" => {
            let paths = Paths::system()?;
            let admin = rd_support_service::interactive_admin();
            let available = admin && verified_status(&paths, &sid, &current).is_ok();
            installation_status(admin, Some(available), paths.config().try_exists()?)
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
    if check(root, &current)? != sid {
        return Err(DENIED.into());
    }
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
        assert!(!version_only("update.snapshot", &json!({"versionOnly":"yes"})).unwrap());
        let ordinary = installation_status(false, Some(false), true);
        assert!(
            ordinary["active"] == false
                && ordinary["inputReady"] == false
                && ordinary["leaseId"].is_null()
        );
        let current = installation_status(true, Some(true), true);
        assert!(current["active"] == false && current["brokerAvailable"] == true);
        assert_eq!(current["inputReady"], true);
        assert!(snapshot(Path::new("."), true, || false).is_err());
        assert!(broker_query("maintenance.repairRD", &|| false).is_err());
    }
    #[test]
    fn missing_or_malformed_transfer_id_has_the_original_wire_error() {
        for args in [
            json!({}),
            json!({"transactionId":".."}),
            json!({"transactionId":"-".repeat(32)}),
        ] {
            let error = update::progress(Path::new("."), &args, &"C".repeat(64)).unwrap_err();
            assert_eq!(
                status_error(&error),
                Some((
                    "update_failed",
                    "Update transaction id must be a UUID in N format."
                ))
            );
        }
        assert!(status_error(&io::ErrorKind::Interrupted.into()).is_none());
    }
}
