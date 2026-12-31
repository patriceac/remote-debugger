//! Only signed repairs and rollbacks of Remote Debugger are actionable.
use crate::{
    control::Awake,
    error_kind,
    feed::{Feed, http_error},
    installer::{Installer, Operation},
    poll, require,
    storage::{self, Paths, Release},
};
use rd_update_job::{MaintenanceOrder as Order, digest_id};
use serde::{Deserialize, Serialize};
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

fn account(paths: &Paths) -> (String, String) {
    if let Ok(bytes) = storage::read(&paths.data.join("console.json"), 8192)
        && let Ok(user) = storage::decode::<Presence>(&bytes)
        && user.seen > OffsetDateTime::now_utc() - Duration::minutes(4)
        && digest_id(&user.account)
        && user.account_name.encode_utf16().count() <= 128
        && !user.account_name.chars().any(char::is_control)
    {
        return (user.account, user.account_name);
    }
    Default::default()
}

pub fn poll(feed: &Feed<'_>, installer: &Installer<'_>) -> io::Result<()> {
    let p = installer.paths;
    let (current, name) = account(p);
    let _ = feed.presence(&current, &name);
    feed.stop.check()?;
    let jobs = feed.jobs()?;
    storage::remove(&p.install.join("maintenance-error.json"))?;
    for item in jobs {
        // Older queues can contain a separate software order beside an RD repair.
        if item["operation"] == "install" {
            continue;
        }
        let order: Order = serde_json::from_value(item)?;
        order.verify(feed.identity.fingerprint(), OffsetDateTime::now_utc())?;
        recovery(feed, installer, &order)?;
    }
    Ok(())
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
                feed.job_report(&order.id, "downloading", Order::PRODUCT)?;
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
