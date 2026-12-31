//! Public, read-only evidence from the signed updater. Never return private
//! job records, backup slots, arbitrary error text, or unverified file paths.
use super::{Paths, Value, durable, io, json, update_pending, version};
use crate::deployment;
use rd_update_job::{journal::Journal, service::trial, storage::Release};
use serde::Deserialize;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(super) fn registered_updater(paths: &Paths) -> Option<[u32; 4]> {
    if paths.install.join("removing").try_exists().ok()?
        || !trial::registered_updater(paths).ok()?
    {
        return None;
    }
    deployment::updater_version(paths).ok()
}

fn matches_agent(release: &Release, agent: &Value) -> bool {
    release.validate().is_ok()
        && agent["sha256"] == release.sha256
        && agent["fileVersion"].as_str().and_then(|v| version(v).ok())
            == version(&release.version).ok()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Receipt {
    #[serde(flatten)]
    release: Release,
    updater_version: String,
    state: String,
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
}

pub(super) fn receipt(paths: &Paths, updater: [u32; 4], agent: &Value) -> Option<Receipt> {
    let bytes = durable::read(&paths.install.join("ready.json"), 16384).ok()?;
    let value: Receipt = durable::decode(&bytes).ok()?;
    (matches_agent(&value.release, agent)
        && version(&value.updater_version).ok()? == updater
        && matches!(
            value.state.as_str(),
            "ready" | "installed" | "deferred" | "failed" | "recovered"
        ))
    .then_some(value)
}

#[derive(Deserialize)]
struct Failure {
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
    error: String,
}

pub(super) fn transaction(
    paths: &Paths,
    agent: &Value,
    signed_updater: bool,
    receipt: Option<&Receipt>,
    broker: Option<Value>,
) -> io::Result<Option<Value>> {
    let mut status = broker
        .filter(|v| v["active"].is_boolean())
        .unwrap_or_default();
    let journal = Journal(paths);
    // A replacement may start after the broker's reply. Its marker wins over
    // any older receipt. Only the validated journal may describe the target.
    if update_pending(paths)? {
        let mut pending = json!({"active":true,"state":"Replacing"});
        if signed_updater && let Ok(Some(entry)) = journal.pending() {
            pending["candidate"] = json!(entry.release);
        }
        return Ok(Some(pending));
    }
    if status["active"] == true
        || !signed_updater
        || status["state"].as_str().is_some_and(|s| s != "Idle")
    {
        return Ok((!status.is_null()).then_some(status));
    }

    let failed = journal.failed().ok().flatten();
    let held = journal
        .last()
        .ok()
        .flatten()
        .filter(|entry| matches_agent(&entry.release, agent))
        .and_then(|entry| entry.held_back_sha256)
        .filter(|hash| agent["sha256"] != *hash);
    let error = durable::read(&paths.install.join("error.json"), 16384)
        .ok()
        .and_then(|bytes| durable::decode::<Failure>(&bytes).ok())
        .filter(|error| !error.error.is_empty() && receipt.is_none_or(|r| error.at >= r.at));
    if status.is_null() {
        if error.is_none() && receipt.is_none() && held.is_none() && failed.is_none() {
            return Ok(None);
        }
        // A receipt cannot establish live broker availability.
        status = json!({"active":null,"state":"Unknown"});
    }
    if let Some(error) = error {
        status["state"] = json!("Failed");
        status["updatedUtc"] = json!(error.at.format(&Rfc3339).ok());
        status["lastError"] = json!("The Windows updater reported an error.");
    } else {
        if let Some(value) = receipt {
            status["lastOutcome"] = json!(value.state);
            status["updatedUtc"] = json!(value.at.format(&Rfc3339).ok());
        }
        if receipt.is_some_and(|r| r.state == "failed") {
            status["state"] = json!("Failed");
        } else if held.is_some()
            || (failed.is_some() && receipt.is_some_and(|r| r.state == "recovered"))
        {
            status["state"] = json!("RolledBack");
        }
    }
    // A failed candidate can be retained across later, unrelated successful
    // installs. It is historical evidence, never proof of a current failure.
    if let Some(hash) = failed {
        status["failedSha256"] = json!(hash);
    }
    if let Some(hash) = held {
        status["heldBackSha256"] = json!(hash);
    }
    Ok(Some(status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn only_a_matching_receipt_can_supply_an_outcome_and_newer_errors_win() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let p = Paths::new(temp.path().into(), temp.path().into());
        fs::create_dir_all(&p.install)?;
        let agent = json!({"fileVersion":"0.12.7.0","sha256":"A".repeat(64)});
        let receipt_path = p.install.join("ready.json");
        fs::write(
            receipt_path,
            json!({"version":"0.12.7","sha256":agent["sha256"],
            "updaterVersion":"1.2.0","state":"ready","at":"2026-07-01T10:00:00Z"})
            .to_string(),
        )?;
        let updater = [1, 2, 0, 0];
        let value = receipt(&p, updater, &agent).unwrap();
        assert!(receipt(&p, [1, 2, 0, 1], &agent).is_none());
        let stale = json!({"fileVersion":"0.12.7.0","sha256":"B".repeat(64)});
        assert!(receipt(&p, updater, &stale).is_none());
        assert!(transaction(&p, &agent, true, None, None)?.is_none());
        let read = || transaction(&p, &agent, true, Some(&value), None).map(Option::unwrap);
        for (hour, expected) in [(9, "Unknown"), (11, "Failed")] {
            fs::write(
                p.install.join("error.json"),
                json!({
                    "at":format!("2026-07-01T{hour:02}:00:00Z"),"error":"private detail"
                })
                .to_string(),
            )?;
            let observed = read()?;
            assert_eq!(observed["state"], expected);
            assert!(observed["active"].is_null());
            assert!(!observed.to_string().contains("private detail"));
        }
        Ok(())
    }

    #[test]
    fn a_matching_rollback_and_pending_candidate_override_idle_but_stale_records_do_not()
    -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let p = Paths::new(temp.path().into(), temp.path().into());
        fs::create_dir_all(&p.install)?;
        let agent = json!({"fileVersion":"0.12.7.0","sha256":"A".repeat(64)});
        let mut entry = json!({"version":"0.12.7","sha256":"B".repeat(64),"slot":1,
            "restart":true,"relaunch":true,"hashes":[null,null,null,null],
            "heldBackSha256":"C".repeat(64)});
        let read = || {
            transaction(
                &p,
                &agent,
                true,
                None,
                Some(json!({"active":false,"state":"Idle"})),
            )
            .map(Option::unwrap)
        };
        fs::write(p.install.join("installed.json"), entry.to_string())?;
        fs::write(p.install.join("failed.json"), entry.to_string())?;
        let historical = read()?;
        assert_eq!(historical["state"], "Idle");
        assert_eq!(historical["failedSha256"], entry["sha256"]);
        fs::write(p.install.join("applying.json"), entry.to_string())?;
        let applying = read()?;
        assert_eq!(applying["state"], "Replacing");
        assert_eq!(applying["candidate"]["sha256"], entry["sha256"]);
        assert!(applying["candidate"].get("hashes").is_none());
        fs::remove_file(p.install.join("applying.json"))?;
        entry["sha256"] = agent["sha256"].clone();
        fs::write(p.install.join("installed.json"), entry.to_string())?;
        let rolled_back = read()?;
        assert_eq!(rolled_back["state"], "RolledBack");
        assert_eq!(rolled_back["heldBackSha256"], entry["heldBackSha256"]);
        Ok(())
    }
}
