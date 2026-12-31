//! Two-slot update decisions. A journal contains release metadata and hashes,
//! never executable names, destinations or command-line arguments.
use crate::{digest_id, version};
use crate::{
    require, security,
    storage::{self, Paths, Release, hash, remove, replace, suffix},
};
use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf};

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    #[serde(flatten)]
    pub release: Release,
    slot: u8,
    pub restart: bool,
    pub relaunch: bool,
    hashes: [Option<String>; 4],
    pub held_back_sha256: Option<String>,
}

impl Entry {
    fn validate(&self) -> io::Result<()> {
        self.release.validate()?;
        require(
            self.slot <= 1
                && self.hashes.iter().flatten().all(|s| digest_id(s))
                && self.held_back_sha256.as_deref().is_none_or(digest_id),
        )
    }
}

pub struct Journal<'a>(pub &'a Paths);

const PENDING: &str = "applying.json";
const INSTALLED: &str = "installed.json";
const FAILED: &str = "failed.json";

impl Journal<'_> {
    fn record(&self, name: &str) -> io::Result<Option<Entry>> {
        let entry: Option<Entry> = storage::optional(&self.0.install.join(name))?;
        if let Some(record) = &entry {
            record.validate()?;
        }
        Ok(entry)
    }
    pub fn pending(&self) -> io::Result<Option<Entry>> {
        self.record(PENDING)
    }
    pub fn last(&self) -> io::Result<Option<Entry>> {
        self.record(INSTALLED)
    }
    pub fn failed(&self) -> io::Result<Option<String>> {
        Ok(self.record(FAILED)?.map(|e| e.release.sha256))
    }
    fn backup(&self, slot: u8, index: usize) -> PathBuf {
        self.0.data.join(format!("rollback-{slot}-{index}"))
    }

    /// Only a new, explicitly signed forward repair can supersede damaged decisions.
    pub fn quarantine(&self) -> io::Result<()> {
        for name in [INSTALLED, FAILED] {
            if let Err(e) = self.record(name) {
                if e.kind() != io::ErrorKind::InvalidData {
                    return Err(e);
                }
                replace(
                    &self.0.install.join(name),
                    &self.0.data.join(format!("{name}.damaged")),
                )?;
            }
        }
        Ok(())
    }

    pub fn begin(
        &self,
        release: &Release,
        restart: bool,
        relaunch: bool,
        held_back: Option<&str>,
        repair: bool,
    ) -> io::Result<Entry> {
        release.validate()?;
        let pending = self.0.install.join(PENDING);
        if pending.try_exists()? {
            require(repair)?;
            storage::copy(&pending, &self.0.data.join("interrupted.json"))?;
        }
        let slot = u8::from(self.last()?.is_some_and(|e| e.slot == 0));
        let mut hashes: [Option<String>; 4] = Default::default();
        for (i, path) in self.0.targets.iter().enumerate() {
            if path.try_exists()? {
                let backup = self.backup(slot, i);
                storage::copy(path, &backup)?;
                let saved = hash(&backup)?;
                require(saved == hash(path)?)?;
                hashes[i] = Some(saved);
            }
        }
        let entry = Entry {
            release: release.clone(),
            slot,
            restart,
            relaunch,
            hashes,
            held_back_sha256: held_back.map(str::to_owned),
        };
        entry.validate()?;
        storage::write(&pending, &entry)?;
        Ok(entry)
    }

    // A forward repair can supersede an interrupted decision. Only its exact
    // pending release, slot, backup hashes and restart policy may be consumed.
    fn require_pending(&self, expected: &Entry) -> io::Result<()> {
        require(self.pending()?.as_ref() == Some(expected))
    }

    pub fn abandon(&self, expected: &Entry) -> io::Result<()> {
        self.require_pending(expected)?;
        remove(&self.0.install.join(PENDING))
    }

    pub fn commit(&self, next: &Entry) -> io::Result<()> {
        self.require_pending(next)?;
        if self.failed()?.as_ref() == Some(&next.release.sha256) {
            remove(&self.0.install.join(FAILED))?;
        }
        // Reinstalling the same release must preserve the previous intact pair.
        if next.held_back_sha256.is_none()
            && self.last()?.is_some_and(|e| e.release == next.release)
        {
            self.abandon(next)
        } else {
            replace(
                &self.0.install.join(PENDING),
                &self.0.install.join(INSTALLED),
            )
        }
    }

    fn unchanged(&self, entry: &Entry) -> io::Result<bool> {
        for (path, old) in self.0.targets.iter().zip(&entry.hashes) {
            if (if path.try_exists()? {
                Some(hash(path)?)
            } else {
                None
            }) != *old
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub fn restore(&self, entry: &Entry, stop: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        self.require_pending(entry)?;
        // Verify before shutdown and keep the backups pinned through the swap.
        let mut backups = Vec::new();
        for (i, expected) in entry.hashes.iter().enumerate() {
            if let Some(value) = expected {
                let path = self.backup(entry.slot, i);
                storage::safe(&path)?;
                let file = crate::pin_file(&path)?;
                require(crate::digest(&file)? == *value)?;
                backups.push(file);
            }
        }
        if !self.unchanged(entry)? {
            stop()?;
            self.require_pending(entry)?;
            self.restore_files(entry)?;
        }
        replace(&self.0.install.join(PENDING), &self.0.install.join(FAILED))
    }

    fn restore_files(&self, entry: &Entry) -> io::Result<()> {
        for (i, (dest, expected)) in self.0.targets.iter().zip(&entry.hashes).enumerate() {
            let Some(value) = expected else {
                remove(dest)?;
                continue;
            };
            if dest.try_exists()? && hash(dest)? == *value {
                continue;
            }
            let tmp = suffix(dest, ".restore");
            storage::copy(&self.backup(entry.slot, i), &tmp)?;
            require(hash(&tmp)? == *value)?;
            // A missing platform.json has no on-disk ACL to copy.
            let user = if dest == self.0.config() && !dest.try_exists()? {
                let config: serde_json::Value = storage::json(&tmp)?;
                Some(
                    config["registeredUserSid"]
                        .as_str()
                        .ok_or(io::ErrorKind::InvalidData)?
                        .to_owned(),
                )
            } else {
                None
            };
            security::replace(&tmp, dest, user.as_deref())?;
        }
        Ok(())
    }

    /// Supervised installs have their own protected slot. Once a matching
    /// updater record exists, a missing or damaged pair must fail closed.
    pub fn rollback_pair(
        &self,
        current: &Release,
        pin: &str,
    ) -> io::Result<(PathBuf, PathBuf, String)> {
        let previous = self.last()?;
        if let Some(entry) = previous
            && version(&entry.release.version)? >= version(&current.version)?
            && !(entry.release == *current
                && entry.hashes[..2]
                    .iter()
                    .all(|h| h.as_ref() == Some(&current.sha256)))
        {
            require(entry.release == *current)?;
            let digest = entry.hashes[0].as_ref().ok_or(io::ErrorKind::InvalidData)?;
            require(entry.hashes[1].as_ref() == Some(digest))?;
            return verify_pair(
                self.backup(entry.slot, 0),
                self.backup(entry.slot, 1),
                digest,
                &current.sha256,
            );
        }
        let marker: InstallerBackup = storage::json(&self.0.support.join("previous-update.json"))?;
        require(
            !marker.abort
                && guid(&marker.id)
                && marker.publisher == pin
                && marker.candidate == current.sha256
                && marker.application == marker.service,
        )?;
        let backup = |file: &str| {
            self.0
                .transactions()
                .join(format!("{}.old-{file}", marker.id))
        };
        verify_pair(
            backup("app"),
            backup("service"),
            &marker.application,
            &current.sha256,
        )
    }
}

fn verify_pair(
    a: PathBuf,
    b: PathBuf,
    expected: &str,
    current: &str,
) -> io::Result<(PathBuf, PathBuf, String)> {
    require(
        digest_id(expected)
            && expected != current
            && hash(&a)? == expected
            && hash(&b)? == expected,
    )?;
    Ok((a, b, expected.to_owned()))
}

pub fn guid(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Deserialize)]
struct InstallerBackup {
    id: String,
    publisher: String,
    candidate: String,
    application: String,
    service: String,
    #[serde(default)]
    abort: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{Fixture, save};
    use sha2::{Digest, Sha256};
    fn release(ver: &str, data: &[u8]) -> Release {
        Release {
            version: ver.to_string(),
            sha256: format!("{:X}", Sha256::digest(data)),
        }
    }

    #[test]
    fn supervised_rollback_binds_the_current_build_publisher_and_both_backups() -> io::Result<()> {
        let fixture = Fixture::new();
        let p = &fixture.paths;
        std::fs::create_dir(p.transactions())?;
        let journal = Journal(p);
        let current = release("0.12.7", b"new");
        let previous = release("0.12.6", b"prior");
        let pin = "A".repeat(64);
        let id = "b".repeat(32);
        let app = p.transactions().join(format!("{id}.old-app"));
        let service = p.transactions().join(format!("{id}.old-service"));
        for path in [&app, &service] {
            save(path, b"prior")?;
        }
        let record = |id: &str| {
            storage::write(
                &p.support.join("previous-update.json"),
                &serde_json::json!({
                    "id":id, "publisher":pin, "candidate":current.sha256, "application":previous.sha256, "service":previous.sha256
                }),
            )
        };
        record(&id)?;
        assert_eq!(journal.rollback_pair(&current, &pin)?.2, previous.sha256);
        assert!(journal.rollback_pair(&previous, &pin).is_err());
        assert!(journal.rollback_pair(&current, &current.sha256).is_err());
        record(&format!("../{id}"))?;
        assert!(journal.rollback_pair(&current, &pin).is_err());
        record(&id)?;
        save(&service, b"unrelated")?;
        assert!(journal.rollback_pair(&current, &pin).is_err());
        Ok(())
    }

    #[test]
    fn recovery_restores_all_targets_and_missing_broker_at_every_interruption_point() {
        for n in 0..=4 {
            let fixture = Fixture::new();
            let paths = &fixture.paths;
            let journal = Journal(paths);
            let old = release("0.12.6", b"old");
            let new = release("0.12.7", b"new");
            let first = journal.begin(&old, true, false, None, false).unwrap();
            for path in &paths.targets {
                save(path, b"old").unwrap();
            }
            journal.commit(&first).unwrap();
            remove(paths.broker()).unwrap();
            journal.begin(&new, false, true, None, false).unwrap();
            for path in &paths.targets[..n] {
                save(path, b"new").unwrap();
            }
            let after = Journal(paths);
            let mut stopped = false;
            after
                .restore(&after.pending().unwrap().unwrap(), || {
                    stopped = true;
                    Ok(())
                })
                .unwrap();
            assert_eq!(stopped, n != 0);
            assert!(after.pending().unwrap().is_none());
            assert_eq!(after.last().unwrap().unwrap().release, old);
            assert_eq!(after.failed().unwrap().unwrap(), new.sha256);
            for (i, path) in paths.targets.iter().enumerate() {
                if i == 1 {
                    assert!(!path.exists());
                } else {
                    assert_eq!(hash(path).unwrap(), old.sha256);
                }
            }
        }
    }

    #[test]
    fn a_superseded_decision_cannot_consume_the_pending_repair() -> io::Result<()> {
        let fixture = Fixture::new();
        let p = &fixture.paths;
        let journal = Journal(p);
        save(p.app(), b"old")?;
        let release = release("0.12.7", b"new");
        let stale = journal.begin(&release, false, false, None, false)?;
        let current = journal.begin(&release, true, false, None, true)?;
        save(p.app(), b"new")?;
        assert!(journal.abandon(&stale).is_err());
        assert!(journal.commit(&stale).is_err());
        assert!(
            journal
                .restore(&stale, || panic!("stale shutdown"))
                .is_err()
        );
        assert_eq!(journal.pending()?, Some(current));
        assert_eq!(hash(p.app())?, release.sha256);
        Ok(())
    }

    #[test]
    fn damaged_or_missing_final_backup_is_rejected_before_shutdown() {
        let fixture = Fixture::new();
        let paths = &fixture.paths;
        let journal = Journal(paths);
        for p in &paths.targets {
            save(p, b"old").unwrap();
        }
        let new = release("0.12.7", b"new");
        let entry = journal.begin(&new, false, false, None, false).unwrap();
        save(paths.app(), b"new").unwrap();
        save(&journal.backup(0, 3), b"broken").unwrap();
        let stop = || panic!("shutdown before backup verification");
        assert!(journal.restore(&entry, stop).is_err());
        remove(&journal.backup(0, 3)).unwrap();
        assert!(journal.restore(&entry, stop).is_err());
        assert_eq!(hash(paths.app()).unwrap(), new.sha256);
        assert!(journal.pending().unwrap().is_some());
    }

    #[test]
    fn in_place_repair_preserves_the_prior_pair_and_rollback_blocks_reapplication() {
        let fixture = Fixture::new();
        let paths = &fixture.paths;
        let journal = Journal(paths);
        let old = release("0.12.6", b"old");
        let new = release("0.12.7", b"new");
        assert!(old.forward_or_same(&new).is_err());
        assert!(
            release("0.12.7", b"substitution")
                .forward_or_same(&new)
                .is_err()
        );
        assert!(new.forward_or_same(&new).is_ok());
        for p in &paths.targets[..2] {
            save(p, b"old").unwrap();
        }
        let install = journal.begin(&new, false, false, None, false).unwrap();
        for p in &paths.targets[..2] {
            save(p, b"new").unwrap();
        }
        journal.commit(&install).unwrap();
        remove(paths.broker()).unwrap();
        let repair = journal.begin(&new, false, false, None, true).unwrap();
        save(paths.broker(), b"new").unwrap();
        journal.commit(&repair).unwrap();
        assert_eq!(journal.rollback_pair(&new, "").unwrap().2, old.sha256);
        let rollback = journal
            .begin(&old, false, false, Some(&new.sha256), false)
            .unwrap();
        journal.commit(&rollback).unwrap();
        assert_eq!(
            journal.last().unwrap().unwrap().held_back_sha256,
            Some(new.sha256)
        );
    }

    #[test]
    fn damaged_decisions_can_only_be_superseded_by_repair() {
        let fixture = Fixture::new();
        let paths = &fixture.paths;
        let journal = Journal(paths);
        let new = release("0.12.7", b"new");
        for name in [PENDING, INSTALLED, FAILED] {
            save(&paths.install.join(name), b"bad").unwrap();
        }
        journal.quarantine().unwrap();
        assert!(journal.pending().is_err());
        assert!(journal.last().unwrap().is_none());
        assert!(journal.failed().unwrap().is_none());
        assert!(journal.begin(&new, false, false, None, false).is_err());
        journal.begin(&new, false, false, None, true).unwrap();
        assert_eq!(
            storage::read(&paths.data.join("interrupted.json"), 16).unwrap(),
            b"bad"
        );
    }
}
