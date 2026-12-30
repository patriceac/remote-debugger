//! Signed repairs and the existing per-account software mailbox. SYSTEM only
//! issues a bounded lease. It never accepts a program, URL or command to run.
use crate::{
    control::Awake,
    error_kind,
    feed::{Feed, http_error},
    installer::{Installer, Operation},
    poll, require,
    storage::{self, Paths, Release},
};
use rd_update_job::{MaintenanceOrder as Order, digest_id};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{io, path::Path};
use time::{Duration, OffsetDateTime, serde::rfc3339};

#[derive(Serialize, Deserialize)]
struct Receipt {
    id: String,
    actor: String,
    operation: String,
    version: String,
    sha256: String,
    state: String,
    detail: String,
    #[serde(with = "rfc3339")]
    at: OffsetDateTime,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Presence {
    account: String,
    account_name: String,
    #[serde(with = "rfc3339")]
    seen: OffsetDateTime,
}

#[derive(Serialize, Deserialize)]
struct Ticket {
    order: Order,
    phase: String,
    #[serde(with = "rfc3339")]
    until: OffsetDateTime,
}

const LEASE: Duration = Duration::seconds(90);

#[derive(Deserialize)]
struct ResultCode {
    id: String,
    phase: String,
    exit: i32,
    #[serde(with = "rfc3339")]
    at: OffsetDateTime,
    #[serde(with = "rfc3339")]
    until: OffsetDateTime,
}
impl ResultCode {
    fn answers(&self, request: &Ticket) -> bool {
        self.id == request.order.id
            && self.phase == request.phase
            && (self.until == request.until || self.at >= request.until - LEASE)
    }
    fn label(&self) -> String {
        const EXITS: [&str; 14] = [
            "Prepared",
            "PendingActivation",
            "Installed",
            "Retry",
            "NoUser",
            "Elevated",
            "InvalidPackage",
            "Failed",
            "Superseded",
            "LauncherPending",
            "StorageFailure",
            "Reverted",
            "InUse",
            "Interrupted",
        ];
        self.exit
            .checked_sub(20)
            .and_then(|i| EXITS.get(i as usize))
            .map_or_else(|| self.exit.to_string(), |v| v.to_string())
    }
}

fn mailbox<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    if path.try_exists()? {
        storage::decode(&storage::read(path, 8192)?).map(Some)
    } else {
        Ok(None)
    }
}

fn account(paths: &Paths) -> (String, String) {
    if let Ok(Some(user)) = mailbox::<Presence>(&paths.data.join("console.json"))
        && user.seen > OffsetDateTime::now_utc() - Duration::minutes(4)
        && digest_id(&user.account)
        && user.account_name.encode_utf16().count() <= 128
        && !user.account_name.chars().any(char::is_control)
    {
        return (user.account, user.account_name);
    }
    Default::default()
}

pub fn poll(feed: &Feed<'_>, installer: &Installer<'_>) -> io::Result<bool> {
    let p = installer.paths;
    let (mut current, name) = account(p);
    if feed.presence(&current, &name).is_err() {
        current.clear();
    }
    feed.stop.check()?;
    let mut jobs = feed.jobs()?;
    storage::remove(&p.install.join("maintenance-error.json"))?;
    jobs.sort_by_key(|value| value["operation"] == "install");
    let mut active = false;
    for item in jobs {
        let order: Order = serde_json::from_value(item.clone())?;
        order.verify(feed.identity.fingerprint(), OffsetDateTime::now_utc())?;
        if order.is_software() {
            if order.account == current {
                require(item.get("state").is_some())?;
                active |= software(feed, p, order, item["state"].as_str().unwrap_or_default())?;
            }
        } else {
            recovery(feed, installer, &order)?;
        }
    }
    Ok(active)
}

fn save(
    history: &mut Vec<Receipt>,
    path: &Path,
    order: &Order,
    state: &str,
    detail: &str,
) -> io::Result<()> {
    history.retain(|entry| entry.id != order.id);
    history.push(Receipt {
        id: order.id.clone(),
        actor: order.actor.clone(),
        operation: order.operation.clone(),
        version: order.version.clone(),
        sha256: order.sha256.clone(),
        state: state.to_owned(),
        detail: detail.to_owned(),
        at: OffsetDateTime::now_utc(),
    });
    storage::write(path, history)
}

fn recheck(feed: &Feed<'_>, paths: &Paths, order: &Order) -> io::Result<()> {
    feed.stop.check()?;
    require(paths.allowed(feed.identity.fingerprint())?)?;
    order.verify(&paths.enrolled()?, OffsetDateTime::now_utc())
}

fn recovery(feed: &Feed<'_>, installer: &Installer<'_>, order: &Order) -> io::Result<()> {
    let p = installer.paths;
    let audit = p.data.join("maintenance.json");
    let mut history: Vec<Receipt> = storage::optional(&audit)?.unwrap_or_default();
    let cutoff = OffsetDateTime::now_utc() - Duration::days(14);
    history.retain(|entry| entry.at >= cutoff);
    if let Some(previous) = history.iter().find(|r| r.id == order.id) {
        return feed.job_report(&order.id, &previous.state, &previous.detail);
    }
    let stage = p.data.join("repair.exe");
    let attempt = (|| {
        let item = Release {
            version: order.version.clone(),
            sha256: order.sha256.clone(),
        };
        let operation = match order.operation.as_str() {
            "repair" => {
                let manifest = feed.check()?;
                require(manifest.release == item)?;
                feed.job_report(&order.id, "downloading", "remote-debugger")?;
                feed.stage(&manifest, &stage)?;
                Operation::Repair
            }
            "rollback" => Operation::Rollback,
            _ => return Err(io::ErrorKind::PermissionDenied.into()),
        };
        feed.job_report(&order.id, "installing", &order.operation)?;
        recheck(feed, p, order)?;
        // Persist the claim before mutation. A repeated order or lost
        // acknowledgement can never apply a second rollback.
        save(&mut history, &audit, order, "failed", "interrupted")?;
        let _power = Awake::request();
        installer.apply(operation, &item)
    })();
    let (state, detail) = match attempt {
        Ok("deferred") => {
            history.retain(|entry| entry.id != order.id);
            storage::write(&audit, &history)?;
            return feed.job_report(&order.id, "waiting", "busy");
        }
        Ok(state) => (state, order.operation.as_str()),
        Err(e) if e.kind() == io::ErrorKind::Interrupted || http_error(&e).is_some() => {
            return Err(e);
        }
        Err(e) => ("failed", error_kind(&e)),
    };
    save(&mut history, &audit, order, state, detail)?;
    storage::remove(&stage)?;
    if matches!(state, "installed" | "rolledBack")
        && let Some(entry) = installer.journal().last()?
    {
        poll::receipt(p, "installed", &entry.release)?;
        feed.report("installed", &entry.release)?;
    }
    feed.job_report(&order.id, state, detail)
}

#[derive(Debug, PartialEq)]
enum Next {
    Active,
    Wait,
    Issue(&'static str),
    Report(&'static str, String),
}

fn next(
    order: &Order,
    state: &str,
    request: Option<&Ticket>,
    result: Option<&ResultCode>,
    now: OffsetDateTime,
) -> Next {
    if let Some(ticket) = request
        && ticket.order.id == order.id
        && ticket.until > now
        && !result.is_some_and(|r| r.answers(ticket))
    {
        return Next::Active;
    }
    let inspect = state == "pendingActivation";
    let initial = if inspect { "inspect" } else { "prepare" };
    let Some(result) = result.filter(|r| r.id == order.id) else {
        return Next::Issue(initial);
    };
    let label = result.label();
    match result.exit {
        22 => Next::Report("installed", "confirmed".into()),
        21 | 29 => {
            let age = now.unix_timestamp() - order.issued;
            let minutes = if age < 15 * 60 {
                2
            } else if age < 60 * 60 {
                10
            } else {
                30
            };
            if result.at <= now - Duration::minutes(minutes) {
                Next::Issue("inspect")
            } else if !inspect {
                Next::Report("pendingActivation", label)
            } else {
                Next::Wait
            }
        }
        20 => Next::Issue(if inspect { "inspect" } else { "install" }),
        32 => {
            if result.at <= now - Duration::minutes(2) {
                Next::Issue("install")
            } else if state != "waiting" {
                Next::Report("waiting", label)
            } else {
                Next::Wait
            }
        }
        23 | 24 => {
            if result.at <= now - Duration::seconds(45) {
                Next::Issue(initial)
            } else if !inspect {
                Next::Report("waiting", label)
            } else {
                Next::Wait
            }
        }
        _ => Next::Report("failed", label),
    }
}

fn software(feed: &Feed<'_>, paths: &Paths, order: Order, state: &str) -> io::Result<bool> {
    let path = paths.data.join("software-request.json");
    let request = mailbox::<Ticket>(&path)?;
    let result = mailbox::<ResultCode>(&paths.data.join("software-result.json"))?;
    let phase = match next(
        &order,
        state,
        request.as_ref(),
        result.as_ref(),
        OffsetDateTime::now_utc(),
    ) {
        Next::Active => return Ok(true),
        Next::Wait => return Ok(false),
        Next::Report(outcome, detail) => {
            feed.job_report(&order.id, outcome, &detail)?;
            return Ok(false);
        }
        Next::Issue(phase) => phase,
    };
    if phase == "inspect"
        && state != "pendingActivation"
        && let Some(result) = &result
    {
        feed.job_report(&order.id, "pendingActivation", &result.label())?;
    }
    let status = match phase {
        "inspect" => "pendingActivation",
        "install" => "installing",
        _ => "downloading",
    };
    feed.job_report(&order.id, status, phase)?;
    recheck(feed, paths, &order)?;
    if account(paths).0 != order.account {
        return Ok(false);
    }
    let ticket = Ticket {
        order,
        phase: phase.to_string(),
        until: OffsetDateTime::now_utc() + LEASE,
    };
    storage::write(&path, &ticket)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn in_progress_lease_blocks_replay_and_newer_answered_lease_is_recognized() {
        let now = OffsetDateTime::now_utc();
        let order = Order {
            id: "a".repeat(32),
            actor: "C".repeat(64),
            account: "A".repeat(64),
            target: "D".repeat(64),
            version: "0.1.1".into(),
            sha256: "B".repeat(64),
            package_id: "solitaire-collection".into(),
            operation: "install".into(),
            signature: "A".repeat(88),
            issued: now.unix_timestamp(),
            expires: now.unix_timestamp() + 300,
        };
        let ticket = Ticket {
            order: order.clone(),
            phase: "prepare".into(),
            until: now + LEASE,
        };
        let mut result = ResultCode {
            id: order.id.clone(),
            phase: "prepare".into(),
            exit: 20,
            at: now,
            until: now,
        };
        assert_eq!(next(&order, "", Some(&ticket), None, now), Next::Active);
        assert_eq!(
            next(&order, "", Some(&ticket), Some(&result), now),
            Next::Issue("install")
        );
        result.exit = 21;
        assert_eq!(
            next(&order, "pendingActivation", None, Some(&result), now),
            Next::Wait
        );
        assert_eq!(
            next(
                &order,
                "pendingActivation",
                None,
                Some(&result),
                now + Duration::minutes(3)
            ),
            Next::Issue("inspect")
        );
        result.exit = 22;
        assert_eq!(
            next(&order, "", None, Some(&result), now),
            Next::Report("installed", "confirmed".into())
        );
        let mut encoded = serde_json::to_value(&ticket).unwrap();
        assert_eq!(encoded["order"]["packageId"], "solitaire-collection");
        assert!(encoded["order"].get("isSoftware").is_none());
        encoded["phase"] = serde_json::json!("inspect");
        let inspect: Ticket = serde_json::from_value(encoded).unwrap();
        assert!(!result.answers(&inspect));
    }
}
