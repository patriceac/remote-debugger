//! Windows maintenance jobs for the desktop and its command line.
use rd_controller::{Controller, jobs::Submission};
use rd_update_job::{
    MaintenanceOrder, Publisher, WindowsManifest, digest_id, user_package::UserPackage,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io;

const GAME: &str = "solitaire-collection";
const DEBUGGER: &str = "remote-debugger";

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Request {
    Status,
    Software,
    Debugger,
    Submit(Submission),
    Command {
        verb: String,
        device: String,
        account: String,
        package: String,
        id: String,
    },
}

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

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Job {
    order: MaintenanceOrder,
    state: String,
    detail: String,
    updated_utc: String,
}

#[derive(Deserialize, Serialize)]
struct Status {
    devices: Vec<Device>,
    jobs: Vec<Job>,
}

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

#[derive(Serialize)]
struct Release {
    product: String,
    version: String,
    sha256: String,
}

fn release(
    client: &Controller,
    software: bool,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<Release> {
    let bytes = client.maintenance_release(software, cancelled)?;
    if software {
        let package = UserPackage::parse(&bytes, None)?;
        Ok(Release {
            product: package.product,
            version: package.version,
            sha256: package.sha256,
        })
    } else {
        let publisher = Publisher::inspect(&std::env::current_exe()?)?;
        let item = WindowsManifest::parse(&bytes, &publisher)?;
        Ok(Release {
            product: item.product,
            version: item.version,
            sha256: item.sha256,
        })
    }
}

fn status(client: &Controller, cancelled: &dyn Fn() -> bool) -> io::Result<Status> {
    Ok(serde_json::from_slice(
        &client.maintenance_status(cancelled)?,
    )?)
}

impl Request {
    pub(super) fn run(
        self,
        client: &Controller,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<Value> {
        let (verb, device, account, package, id) = match self {
            Self::Status => return Ok(json!(status(client, cancelled)?)),
            Self::Software | Self::Debugger => {
                return Ok(json!(release(
                    client,
                    matches!(self, Self::Software),
                    cancelled
                )?));
            }
            Self::Submit(request) => {
                return Ok(json!(client.maintenance_submit(request, cancelled)?));
            }
            Self::Command {
                verb,
                device,
                account,
                package,
                id,
            } => (verb, device, account, package, id),
        };
        if verb == "maintenance-cancel" {
            client.maintenance_cancel(&id, cancelled)?;
            return Ok(json!({"ok":true,"id":id,"state":"cancelled"}));
        }
        let status = status(client, cancelled)?;
        if verb == "maintenance-status" {
            return Ok(status.for_cli());
        }
        let target = status.find(&device.to_ascii_uppercase())?;
        let invalid = || {
            io::Error::other(
                "Unknown package, missing installed version, or invalid maintenance operation.",
            )
        };
        let (operation, package_id, version, sha256) = match verb.as_str() {
            "maintenance-install" if package == GAME => {
                let game = release(client, true, cancelled)?;
                ("install", game.product, game.version, game.sha256)
            }
            "maintenance-install" => {
                let mut entries = client
                    .catalog_list(cancelled)?
                    .into_iter()
                    .filter(|e| e.id == package);
                let entry = entries
                    .next()
                    .filter(|_| entries.next().is_none())
                    .ok_or_else(|| {
                        io::Error::other(
                            "The selected application is absent from the private catalog.",
                        )
                    })?;
                ("install", entry.id, entry.version, entry.sha256)
            }
            "maintenance-repair" => {
                let item = release(client, false, cancelled)?;
                ("repair", DEBUGGER.into(), item.version, item.sha256)
            }
            "maintenance-rollback" => (
                "rollback",
                DEBUGGER.into(),
                target.version.clone().ok_or_else(invalid)?,
                target.sha256.clone().ok_or_else(invalid)?,
            ),
            _ => return Err(invalid()),
        };
        let request = Submission {
            target: target.target.clone(),
            operation: operation.into(),
            package_id,
            version,
            sha256,
            account: if operation == "install" {
                account.to_ascii_uppercase()
            } else {
                "-".into()
            },
            device_account: target.account.clone(),
        };
        let id = client.maintenance_submit(request, cancelled)?;
        Ok(json!({"ok":true,"id":id,"state":"queued"}))
    }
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
                "order":{"id":"job","actor":"actor","target":"T","operation":"repair",
                    "packageId":DEBUGGER,"version":"1.0.0","sha256":"hash","account":"-",
                    "issued":1,"expires":2,"signature":"signature"}}]
        }))
        .unwrap();
        assert_eq!(status.find(&id).unwrap().target, "T");
        status.devices.push(serde_json::from_value(device).unwrap());
        assert!(status.find(&id).is_err());
        let job = &status.for_cli()["jobs"][0];
        assert_eq!(job["id"], "job");
        for key in ["actor", "signature", "issued", "sha256", "order"] {
            assert!(job.get(key).is_none());
        }
    }
}
