//! Verify the native resources and the exact complementary files shipped in
//! the signed local installer. Only this fixed inventory can choose a target.
use super::{Assets, PUBLISHER, need, verify};
use crate::desktop_install;
use rd_update_job::{
    SignedImageIdentity, digest,
    storage::{self, Paths},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};

pub(super) const DESKTOP: &str = "RemoteDebugger.Desktop.exe";
pub(super) const TRAY: &str = "RemoteDebugger.Tray.exe";
pub(super) const STANDBY: &str = "RemoteDebugger.Standby.exe";
pub(super) const JOB: &str = "RemoteDebugger.UpdateJob.exe";
pub(super) const UPDATER: &str = "RemoteDebugger.Updater.exe";
// Earlier 0.12.7 hosts remove this file under their own signed recovery policy.
// Never adopt, replace or delete an orphan from an earlier slot.
const LEGACY_SERVICE: &str = "RemoteDebugger.Service.dll";
pub(super) const BUILD: &str = "build-info.json";

pub(super) const CODECS: [&str; 5] = [
    r"codecs\avcodec-63.dll",
    r"codecs\avutil-61.dll",
    r"codecs\swscale-10.dll",
    r"codecs\swresample-7.dll",
    r"codecs\LICENSE.txt",
];
pub(super) const IMAGES: [&str; 3] = [
    "RemoteDebugger.Notice.dll",
    "RemoteDebugger.FramePrep.dll",
    DESKTOP,
];

pub(super) fn files() -> impl DoubleEndedIterator<Item = &'static str> {
    CODECS.into_iter().chain(IMAGES)
}

pub(super) struct Package<'a> {
    pub assets: &'a Assets,
    pub pins: BTreeMap<String, String>,
}

impl<'a> Package<'a> {
    pub fn load(assets: &'a Assets) -> io::Result<Self> {
        let expected = files()
            .chain([TRAY])
            .map(|name| Ok((name.to_owned(), digest(assets(name)?)?)))
            .collect::<io::Result<_>>()?;
        let mut pins = desktop_install::package(
            assets("RemoteDebugger.Desktop.trial.json")?,
            PUBLISHER,
            expected,
        )
        .ok_or(io::ErrorKind::InvalidData)?;
        for name in [STANDBY, JOB, UPDATER] {
            pins.insert(name.into(), digest(assets(name)?)?);
        }
        // Both children authenticate the exact signed counterpart they launch.
        for (parent, child) in [(TRAY, DESKTOP), (UPDATER, JOB)] {
            need(
                assets(parent)?
                    .windows(64)
                    .any(|s| s == pins[child].as_bytes()),
            )?;
        }
        Ok(Self { assets, pins })
    }

    pub fn build(&self, path: &Path, candidate: &str) -> io::Result<Vec<u8>> {
        let bytes = storage::read(path, 65536)?;
        need(desktop_install::build(
            &bytes,
            candidate,
            &self.pins[DESKTOP],
            [STANDBY, TRAY, JOB, UPDATER].map(|name| self.pins[name].clone()),
        ))?;
        Ok(bytes)
    }

    pub fn staged(&self, helper: &Path) -> io::Result<()> {
        let guarded = helper
            .parent()
            .and_then(Path::parent)
            .ok_or(io::ErrorKind::InvalidInput)?;
        let stage = guarded
            .parent()
            .ok_or(io::ErrorKind::InvalidInput)?
            .join("native-desktop");
        self.verify_files(&stage)?;
        for name in [STANDBY, TRAY, JOB, UPDATER] {
            self.sidecar(&guarded.join("payload").join(name), name)?;
        }
        Ok(())
    }

    pub fn sidecar(&self, path: &Path, name: &str) -> io::Result<()> {
        let _held = verify(path, &self.pins[name])?;
        let identity = SignedImageIdentity::inspect(path, PUBLISHER)?;
        let expected = if matches!(name, JOB | UPDATER) {
            "RemoteDebugger.Updater.dll"
        } else {
            name
        };
        need(identity.original == expected)?;
        if name == UPDATER {
            need(rd_update_job::version(&identity.file_version)? == [1, 2, 0, 0])?;
        }
        Ok(())
    }

    pub fn verify_files(&self, directory: &Path) -> io::Result<()> {
        require_retired_service_absent(directory)?;
        self.codecs(directory)?;
        for name in IMAGES {
            verify(&directory.join(name), &self.pins[name])?;
        }
        Ok(())
    }

    pub fn codecs(&self, directory: &Path) -> io::Result<()> {
        let folder = directory.join("codecs");
        storage::safe(&folder)?;
        let names = std::fs::read_dir(&folder)?
            .map(|entry| Ok(Path::new("codecs").join(entry?.file_name())))
            .collect::<io::Result<BTreeSet<_>>>()?;
        need(names == CODECS.into_iter().map(std::path::PathBuf::from).collect())?;
        for name in CODECS {
            need(storage::hash(&directory.join(name))? == self.pins[name])?;
        }
        Ok(())
    }
}

/// Normal launch reads only the signed manifest and requested resource. A
/// full hash pass over the codecs and recovery payload is reserved for setup.
pub(super) fn launch_pin(assets: &Assets, name: &str) -> io::Result<String> {
    let pins = desktop_install::manifest(assets("RemoteDebugger.Desktop.trial.json")?, PUBLISHER)
        .ok_or(io::ErrorKind::InvalidData)?;
    let hash = digest(assets(name)?)?;
    need(pins.get(name) == Some(&hash))?;
    Ok(hash)
}

fn require_retired_service_absent(directory: &Path) -> io::Result<()> {
    let path = directory.join(LEGACY_SERVICE);
    storage::safe(&path)?;
    need(!path.try_exists()?)
}

pub(super) fn require_empty(p: &Paths) -> io::Result<()> {
    require_retired_service_absent(&p.product)?;
    for name in IMAGES.into_iter().chain(["codecs"]) {
        let path = p.product.join(name);
        storage::safe(&path)?;
        need(!path.try_exists()?)?;
    }
    storage::safe(&p.product.join(BUILD))
}

#[test]
fn previous_worker_must_remove_the_old_service_dll() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    require_retired_service_absent(temp.path())?;
    let path = temp.path().join(LEGACY_SERVICE);
    std::fs::write(&path, "historical image")?;
    assert!(require_retired_service_absent(temp.path()).is_err());
    assert_eq!(std::fs::read_to_string(path)?, "historical image");
    Ok(())
}

#[test]
fn recovery_requires_the_exact_pinned_codec_inventory() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    std::fs::create_dir(dir.join("codecs"))?;
    let mut pins = BTreeMap::new();
    for name in CODECS {
        std::fs::write(dir.join(name), name.as_bytes())?;
        pins.insert(name.to_owned(), digest(name.as_bytes())?);
    }
    let package = Package {
        assets: &|_| unreachable!(),
        pins,
    };
    package.codecs(dir)?;
    let extra = dir.join(r"codecs\unrelated");
    std::fs::create_dir(&extra)?;
    assert!(package.codecs(dir).is_err());
    std::fs::remove_dir(extra)?;
    std::fs::write(dir.join(CODECS[0]), b"changed")?;
    assert!(package.codecs(dir).is_err());
    std::fs::remove_file(dir.join(CODECS[0]))?;
    assert!(package.codecs(dir).is_err());
    Ok(())
}
