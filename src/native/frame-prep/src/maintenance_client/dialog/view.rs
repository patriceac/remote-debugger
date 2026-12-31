use super::{DEBUGGER, GAME, Job, Model, Submission};
use rd_update_job::digest_id;
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const STRINGS: &[(&str, [&str; 3])] = include!(concat!(env!("OUT_DIR"), "/maintenance_strings.rs"));

impl Model {
    pub(super) fn text(&self, key: &str) -> &'static str {
        let Ok(i) = STRINGS.binary_search_by(|(name, _)| name.cmp(&key)) else {
            return "";
        };
        let translations = &STRINGS[i].1;
        translations
            .get(self.language)
            .copied()
            .unwrap_or(translations[0])
    }

    fn selection(&self) -> Option<(&str, &str, &str)> {
        let item = if !self.debugger {
            self.packages.get(self.selected)?
        } else if self.rollback {
            let d = self.device.as_ref()?;
            return Some((DEBUGGER, d.version.as_deref()?, d.sha256.as_deref()?));
        } else {
            self.release.as_ref()?
        };
        Some((&item.id, &item.version, &item.hash))
    }

    // Both the enabled button and the outgoing order use this same decision.
    fn decision(&self) -> (&'static str, Option<&Job>, Option<Submission>) {
        let blocked = |key| (key, None, None);
        if self.busy || !self.loaded {
            return blocked("Loading");
        }
        if self.error.is_some() {
            return blocked("MaintFailed");
        }
        if self.queued {
            return blocked("MaintQueued");
        }
        if self.offline {
            return blocked("MaintUnavailable");
        }
        let Some(device) = &self.device else {
            return blocked("MaintUnenrolled");
        };
        if self.target_changed || (!self.debugger && self.account_changed) {
            return blocked("MaintChanged");
        }
        if !self.debugger && !digest_id(&device.account) {
            return blocked("MaintNoAccount");
        }
        let Some((id, version, hash)) = self.selection() else {
            return blocked("MaintNoRelease");
        };
        let (operation, ready) = if !self.debugger {
            ("install", "MaintInstallReady")
        } else if self.rollback {
            ("rollback", "MaintRollbackReady")
        } else {
            ("repair", "MaintRepairReady")
        };
        // An active job wins over newer history, even when it targets a
        // different package or account on this PC's software channel.
        let mut latest = None;
        let mut current = None;
        for job in &self.jobs {
            let order = &job.order;
            if order.target != device.target || order.is_software() == self.debugger {
                continue;
            }
            let active = matches!(
                job.state.as_str(),
                "queued" | "waiting" | "downloading" | "installing"
            );
            let same = order.operation == operation
                && order.package_id == id
                && (self.debugger || order.account == device.account && order.sha256 == hash);
            let Ok(timestamp) = OffsetDateTime::parse(&job.updated_utc, &Rfc3339) else {
                return blocked("MaintUnavailable");
            };
            let rank = (active, timestamp);
            if (active || same) && latest.is_none_or(|old| rank > old) {
                latest = Some(rank);
                current = Some((job, same));
            }
        }
        let (key, job) = match current {
            Some((_, false)) => return blocked("MaintOtherJob"),
            Some((job, true)) => {
                let key = match job.state.as_str() {
                    "queued" => "MaintQueued",
                    "waiting" if job.detail == "InUse" => "MaintInUse",
                    "waiting" => "MaintWaiting",
                    "downloading" => "MaintDownloading",
                    "installing" => "MaintInstalling",
                    "pendingActivation" => "MaintNextLaunch",
                    "installed" => "MaintInstalled",
                    "rolledBack" => "MaintRolledBack",
                    "superseded" => "MaintSuperseded",
                    "cancelled" => "MaintCancelled",
                    "revoked" => "MaintRevoked",
                    "expired" => "MaintExpired",
                    _ => "MaintFailed",
                };
                if matches!(
                    job.state.as_str(),
                    "queued" | "waiting" | "downloading" | "installing" | "pendingActivation"
                ) || (!self.debugger && job.state == "installed")
                {
                    return (key, Some(job), None);
                }
                (key, Some(job))
            }
            None => (ready, None),
        };
        let request = Submission {
            target: device.target.clone(),
            operation: operation.into(),
            package_id: id.into(),
            version: version.into(),
            sha256: hash.into(),
            account: if self.debugger {
                "-".into()
            } else {
                device.account.clone()
            },
            device_account: device.account.clone(),
        };
        (key, job, Some(request))
    }

    pub(super) fn submission(&self) -> Option<Submission> {
        self.decision().2
    }

    pub(super) fn display(&self) -> Value {
        let t = |key| self.text(key);
        let device = self.device.as_ref();
        let item = self.selection();
        let rollback = self.debugger && self.rollback;
        let (options, selected, heading, caption, identity) = if self.debugger {
            (
                vec![
                    t("MaintRepairOption").into(),
                    t("MaintRollbackOption").into(),
                ],
                usize::from(self.rollback),
                "MaintInstalledVersion",
                "Action",
                device.and_then(|d| d.version.as_deref()),
            )
        } else {
            let mut labels: Vec<_> = self.packages.iter().map(|p| p.name.clone()).collect();
            if labels.is_empty() {
                labels.push(
                    t(if self.loaded {
                        "MaintChoose"
                    } else {
                        "Loading"
                    })
                    .into(),
                );
            }
            labels.extend([t("MaintSearchMore").into(), t("MaintBrowseMore").into()]);
            if item.is_some_and(|(id, _, _)| id != GAME) {
                labels.push(format!("{}…", t("MaintRemove")));
            }
            (
                labels,
                self.selected,
                "MaintAccount",
                "Application",
                device
                    .map(|d| d.account_name.as_str())
                    .filter(|s| !s.is_empty()),
            )
        };
        let (action, hint) = if rollback {
            ("MaintRollback", "MaintRollbackHint")
        } else if self.debugger {
            ("MaintRepair", "MaintRepairHint")
        } else if item.is_some_and(|(id, _, _)| id == GAME) {
            ("MaintInstallUpdate", "MaintSolitaireHint")
        } else {
            ("MaintInstall", "MaintInstallHint")
        };
        let version = if rollback {
            t("MaintPrevious")
        } else {
            item.map_or("—", |(_, v, _)| v)
        };
        let (key, job, request) = self.decision();
        let status = t(key);
        let detail = match job {
            Some(j) => format!("{status} · {} · {}", j.order.version, j.detail),
            None if key == "MaintFailed" => self.error.clone().unwrap_or_default(),
            None => status.into(),
        };
        json!({
            "Title":t("MaintTitle"), "Target":self.computer, "Close":t("Close"),
            "First":t("MaintSoftware"), "Second":"Remote Debugger",
            "Heading":t(heading), "Identity":identity.unwrap_or("—"), "Caption":t(caption),
            "VersionLabel":t(if rollback { "MaintRestore" } else { "MaintVersion" }),
            "Version":version, "Hint":t(hint), "Action":t(action), "Status":status, "Detail":detail,
            "Options":options, "Selected":selected, "Debugger":self.debugger, "Busy":self.busy,
            "CanChoose":self.loaded && !self.busy, "CanSubmit":request.is_some(),
            "Failed":matches!(key, "MaintUnavailable" | "MaintUnenrolled" | "MaintChanged" | "MaintNoRelease" | "MaintFailed" | "MaintRevoked" | "MaintExpired"),
            "Done":matches!(key, "MaintInstalled" | "MaintRolledBack"),
            "Dark":false, "HighContrast":false, "Add":null
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::Choice;
    use super::*;

    #[test]
    fn active_jobs_block_only_their_pc_and_channel() {
        let account = "A".repeat(64);
        let game = || Choice {
            name: "Solitaire Collection".into(),
            id: GAME.into(),
            version: "1.4.0".into(),
            hash: "B".repeat(64),
        };
        let job = |target: &str, user: &str, state: &str| {
            serde_json::from_value(json!({
                "order":{"id":"job","actor":"admin","target":target,"operation":"install",
                    "packageId":GAME,"version":"1.4.0","sha256":game().hash,"account":user,
                    "issued":1,"expires":2,"signature":""},
                "state":state,"detail":"","updatedUtc":"2026-01-02T03:04:05Z"
            }))
            .unwrap()
        };
        let mut model = Model {
            loaded: true,
            device: Some(
                serde_json::from_value(json!({"fingerprint":"pc","target":"target",
                "account":account,"accountName":"Alice","active":true}))
                .unwrap(),
            ),
            packages: vec![game()],
            jobs: vec![
                job("other", &account, "installing"),
                job("target", &account, "pendingActivation"),
            ],
            ..Model::default()
        };
        assert_eq!(model.display()["Status"], model.text("MaintNextLaunch"));
        assert!(model.submission().is_none());
        model.jobs.push(job("target", "other", "queued"));
        assert_eq!(model.display()["Status"], model.text("MaintOtherJob"));
        assert!(model.submission().is_none());
        model.debugger = true;
        model.release = Some(Choice {
            id: DEBUGGER.into(),
            ..game()
        });
        assert_eq!(model.submission().unwrap().operation, "repair");
        model.target_changed = true;
        assert!(model.submission().is_none());
    }
}
