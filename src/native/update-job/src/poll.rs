//! The persistent service owns the schedule. A job reports success only after
//! the signed release check and its receipt have both completed.
use crate::{
    control::Awake,
    feed::Feed,
    identity,
    installer::{Installer, Operation},
    legacy, require,
    storage::{self, Cache, Paths, Release, stamp},
};
use rd_device_proof::Identity;
use rd_update_job::{Product, digest, pin_file, version};
use serde_json::json;
use std::io;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use zeroize::Zeroizing;

pub fn identity(paths: &Paths, maintenance: bool) -> io::Result<Identity> {
    let file = paths.data.join("feed.pfx");
    let existing = file.try_exists()?;
    let bytes = if existing || maintenance {
        Zeroizing::new(storage::read(&file, 1024 * 1024)?)
    } else {
        identity::generate()?
    };
    // Verify that the service will be able to use the key before persisting it.
    // Never regenerate an unreadable identity or silently inherit enrollment.
    let identity = Identity::from_pfx(&bytes)?;
    if !existing {
        storage::save(&file, &bytes)?;
    }
    if !maintenance {
        let fingerprint = identity.fingerprint().as_bytes();
        let marker = paths.install.join("identity.txt");
        if !marker.try_exists()? || storage::read(&marker, 4096)? != fingerprint {
            storage::remove(&paths.install.join("ready.json"))?;
            storage::remove(&paths.install.join("enrolled.txt"))?;
            storage::save(&marker, fingerprint)?;
        }
    }
    Ok(identity)
}

pub fn receipt(paths: &Paths, outcome: &str, release: &Release) -> io::Result<()> {
    let at = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(io::Error::other)?;
    storage::write(
        &paths.install.join("ready.json"),
        &json!({
            "version":release.version,"sha256":release.sha256,"state":outcome,"updaterVersion":env!("CARGO_PKG_VERSION"),"at":at
        }),
    )
}

fn report(paths: &Paths, feed: &Feed<'_>, state: &str, baseline: &Release) -> io::Result<()> {
    feed.report(state, baseline)?;
    receipt(paths, state, baseline)?;
    storage::remove(&paths.install.join("error.json"))
}

fn current(
    paths: &Paths,
    pin: &str,
    baseline: &Release,
    cache: Option<&Cache>,
    force: bool,
) -> io::Result<Release> {
    let images = [pin_file(paths.app())?, pin_file(paths.broker())?];
    let stamps = [stamp(&images[0]), stamp(&images[1])];
    let hash = |i: usize| -> io::Result<String> {
        if !force
            && let Some(cache) = cache
            && cache.release == *baseline
            && stamps[i].as_ref() == Some(&cache.stamps[i])
        {
            return Ok(cache.release.sha256.clone());
        }
        digest(&images[i])
    };
    let app = hash(0)?;
    require(hash(1)? == app)?;
    let installed = if app == baseline.sha256 {
        baseline.clone()
    } else {
        // A later supervised install may have superseded the old baseline.
        let actual = Product::inspect(paths.app(), pin)?;
        let number = version(&actual.version)?;
        require(number > version(&baseline.version)? && number[3] == 0)?;
        Release {
            version: format!("{}.{}.{}", number[0], number[1], number[2]),
            sha256: app,
        }
    };
    if cache.is_none_or(|old| {
        old.release != installed
            || stamps
                .iter()
                .zip(&old.stamps)
                .any(|(a, b)| a.as_ref() != Some(b))
    }) {
        Cache::save(paths, pin, &installed, stamps);
    }
    Ok(installed)
}

fn newer(
    release: &Release,
    baseline: &Release,
    failed: Option<&str>,
    held: Option<&str>,
) -> io::Result<bool> {
    Ok(failed != Some(&release.sha256)
        && held != Some(&release.sha256)
        && version(&release.version)? > version(&baseline.version)?)
}

pub fn check(feed: &Feed<'_>, installer: &Installer<'_>, recovered: bool) -> io::Result<()> {
    let p = installer.paths;
    let cache = Cache::load(p, installer.pin);
    let mut baseline = match &cache {
        Some(saved) => saved.release.clone(),
        None => p.baseline()?,
    };
    let journal = installer.journal();
    let last = journal.last()?;
    let held = last.as_ref().and_then(|e| e.held_back_sha256.as_deref());
    if let Some(entry) = &last
        && (held == Some(&baseline.sha256)
            || version(&entry.release.version)? > version(&baseline.version)?
            || (entry.release.version == baseline.version
                && entry.release.sha256 != baseline.sha256))
    {
        baseline = entry.release.clone();
    }
    let manifest = feed.check()?;
    let release = &manifest.release;
    let mut state = if recovered { "recovered" } else { "ready" };
    match current(p, installer.pin, &baseline, cache.as_ref(), recovered) {
        Ok(actual) => baseline = actual,
        Err(_) => state = "failed",
    }
    let first = !p.install.join("ready.json").try_exists()?;
    let failed = journal.failed()?;
    let upgrade = newer(release, &baseline, failed.as_deref(), held)?;
    // First enrollment proves the complete download path without reinstalling.
    require(!first || upgrade || *release == baseline)?;
    let result = (|| {
        if !first && upgrade && legacy::busy(p, false)? {
            report(p, feed, "deferred", &baseline)?;
            loop {
                feed.stop.wait_minute()?;
                require(p.allowed(feed.identity.fingerprint())?)?;
                if !legacy::busy(p, false)? {
                    break;
                }
            }
        }
        if first || upgrade {
            let _power = Awake::request();
            let candidate = p.data.join("candidate.exe");
            feed.stage(&manifest, &candidate)?;
            if first {
                require(state != "failed" || upgrade)?;
                report(p, feed, "ready", &baseline)?;
                if !upgrade {
                    return storage::remove(&candidate);
                }
            }
            feed.report("installing", release)?;
            feed.stop.check()?;
            require(p.allowed(feed.identity.fingerprint())?)?;
            state = installer.apply(Operation::Update, release)?;
            if state == "installed" {
                baseline = release.clone();
            }
            if state != "deferred" {
                storage::remove(&candidate)?;
            }
        } else if failed.as_ref() == Some(&release.sha256) {
            state = if recovered { "recovered" } else { "failed" };
        }
        report(p, feed, state, &baseline)
    })();
    if result.is_err() && feed.stop.check().is_ok() {
        let _ = feed.report("failed", release);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Fixture;
    #[test]
    fn first_enrollment_never_inherits_a_different_identity() {
        let fixture = Fixture::new();
        let p = &fixture.paths;
        let marker = p.install.join("enrolled.txt");
        let receipt = p.install.join("ready.json");
        storage::save(&marker, b"other").unwrap();
        storage::save(&receipt, b"{}").unwrap();
        let id = identity(p, false).unwrap();
        assert!(!marker.exists() && !receipt.exists());
        storage::save(&marker, id.fingerprint().as_bytes()).unwrap();
        assert!(
            p.allowed(identity(p, false).unwrap().fingerprint())
                .unwrap()
        );
        storage::save(&p.data.join("feed.pfx"), b"damaged").unwrap();
        assert!(identity(p, false).is_err());
        assert_eq!(
            storage::read(&p.data.join("feed.pfx"), 16).unwrap(),
            b"damaged"
        );
    }

    #[test]
    fn hash_cache_requires_both_file_identities_and_matches_replacement() {
        let fixture = Fixture::new();
        let p = &fixture.paths;
        for file in &p.targets[..2] {
            storage::save(file, b"old").unwrap();
        }
        let baseline = Release {
            version: "0.12.6".into(),
            sha256: storage::hash(p.app()).unwrap(),
        };
        let pin = "A".repeat(64);
        current(p, &pin, &baseline, None, false).unwrap();
        let cached = Cache::load(p, &pin).unwrap();
        assert_eq!(cached.release, baseline);
        assert!(Cache::load(p, &"A".repeat(63)).is_none());
        storage::save(p.broker(), b"new").unwrap();
        assert!(current(p, &pin, &baseline, Some(&cached), false).is_err());
        assert_ne!(
            stamp(&pin_file(p.broker()).unwrap()).as_ref(),
            Some(&cached.stamps[1])
        );
        let later = Release {
            version: "0.12.7".into(),
            sha256: storage::hash(p.broker()).unwrap(),
        };
        assert!(newer(&later, &baseline, None, None).unwrap());
        assert!(!newer(&later, &baseline, Some(&later.sha256), None).unwrap());
        assert!(!newer(&later, &baseline, None, Some(&later.sha256)).unwrap());
        assert!(!newer(&baseline, &later, None, None).unwrap());
    }
}
