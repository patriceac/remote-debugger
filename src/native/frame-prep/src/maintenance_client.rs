//! Windows maintenance jobs for the desktop and its command line.
mod dialog;

use rd_controller::{Controller, jobs::Submission};
use rd_update_job::{MaintenanceOrder, Publisher, WindowsManifest, digest_id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io;

const DEBUGGER: &str = MaintenanceOrder::PRODUCT;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    fingerprint: String,
    target: String,
    account: String,
    account_name: String,
    active: bool,
    seen_utc: Option<String>,
    version: Option<String>,
    sha256: Option<String>,
    updater_version: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Job {
    order: MaintenanceOrder,
    state: String,
    detail: String,
    updated_utc: String,
}

#[derive(Deserialize)]
struct Status {
    devices: Vec<Device>,
    jobs: Vec<Job>,
}

#[cfg(any(test, feature = "native-host"))]
impl Status {
    fn find(&self, fingerprint: &str) -> io::Result<&Device> {
        let mut matches = self.devices.iter().filter(|d| d.fingerprint == fingerprint);
        matches
            .next()
            .filter(|_| digest_id(fingerprint) && matches.next().is_none())
            .ok_or_else(|| io::Error::other("This PC has no enrolled independent updater."))
    }

    // Only the fields displayed by the CLI may leave the signed client.
    fn for_cli(&self) -> Value {
        let jobs: Vec<_> = self.jobs.iter().map(|job| {
            let order = &job.order;
            json!({"id":order.id,"target":order.target,"operation":order.operation,
                "packageId":order.package_id,"account":order.account,"version":order.version,
                "expires":order.expires,"state":job.state,"detail":job.detail,"updatedUtc":job.updated_utc})
        }).collect();
        json!({"ok":true,"devices":self.devices,"jobs":jobs})
    }
}

fn release(client: &Controller, cancelled: &dyn Fn() -> bool) -> io::Result<WindowsManifest> {
    let bytes = client.maintenance_release(cancelled)?;
    let publisher = Publisher::inspect(&std::env::current_exe()?)?;
    WindowsManifest::parse(&bytes, &publisher)
}

fn status(client: &Controller, cancelled: &dyn Fn() -> bool) -> io::Result<Status> {
    Ok(serde_json::from_slice(
        &client.maintenance_status(cancelled)?,
    )?)
}

#[cfg(any(test, feature = "native-host"))]
pub(super) fn cli<'a>(
    client: &Controller,
    verb: &str,
    option: impl Fn(&str) -> &'a str,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<Value> {
    if verb == "maintenance-cancel" {
        let id = option("--id");
        client.maintenance_cancel(id, cancelled)?;
        return Ok(json!({"ok":true,"id":id,"state":"cancelled"}));
    }
    let status = status(client, cancelled)?;
    if verb == "maintenance-status" {
        return Ok(status.for_cli());
    }
    let target = status.find(&option("--device").to_ascii_uppercase())?;
    let invalid =
        || io::Error::other("Missing installed version or invalid maintenance operation.");
    let (rollback, version, sha256) = match verb {
        "maintenance-repair" => {
            let item = release(client, cancelled)?;
            (false, item.version, item.sha256)
        }
        "maintenance-rollback" => (
            true,
            target.version.clone().ok_or_else(invalid)?,
            target.sha256.clone().ok_or_else(invalid)?,
        ),
        _ => return Err(invalid()),
    };
    let request = Submission {
        target: target.target.clone(),
        rollback,
        version,
        sha256,
    };
    let id = client.maintenance_submit(request, cancelled)?;
    Ok(json!({"ok":true,"id":id,"state":"queued"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_requires_one_matching_device_and_only_returns_public_job_fields() {
        let id = "A".repeat(64);
        let device =
            json!({"fingerprint":id,"target":"T","account":"","accountName":"","active":false});
        let mut status: Status = serde_json::from_value(json!({
            "devices":[device],
            "jobs":[{"state":"queued","detail":"","updatedUtc":"2026-01-02T03:04:05Z",
                "order":{"id":"job","actor":"actor","target":"T","operation":"install",
                    "packageId":"app-fixture","version":"1.0.0","sha256":"hash","account":id,
                    "issued":1,"expires":2,"signature":"signature"}}]
        }))
        .unwrap();
        assert_eq!(status.find(&id).unwrap().target, "T");
        status.devices.push(serde_json::from_value(device).unwrap());
        assert!(status.find(&id).is_err());
        let job = &status.for_cli()["jobs"][0];
        assert_eq!(job["id"], "job");
        assert_eq!(job["operation"], "install");
        assert_eq!(job["packageId"], "app-fixture");
        for key in ["actor", "signature", "issued", "sha256", "order"] {
            assert!(job.get(key).is_none());
        }
    }
}
