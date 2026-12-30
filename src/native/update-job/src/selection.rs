//! Validate the registered Solitaire release and the launcher's current selection.
use crate::{
    VersionInfo, digest, durable,
    order::numbered,
    pin_file, require,
    user_package::{PUBLISHER, UserPackage},
    verify_pinned, version,
};
use serde::Deserialize;
use std::{fs::File, io, path::Path};

const PRODUCT: &str = "Solitaire Collection";
const LAUNCHER: &str = "Solitaire Collection Launcher";
const EXE: &str = "SolitaireCollection.exe";

/// Wire values shared with SoftwareMailbox and ResultCode::label.
#[derive(Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum SoftwareExit {
    PendingActivation = 21,
    Installed = 22,
    Failed = 27,
    Superseded = 28,
    LauncherPending = 29,
    Reverted = 31,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Selection {
    #[serde(alias = "Version")]
    version: String,
    #[serde(alias = "Sha256", alias = "SHA256", default)]
    sha256: String,
    #[serde(alias = "Confirmed", default)]
    confirmed: bool,
    #[serde(alias = "LauncherPending", default)]
    launcher_pending: bool,
}

impl UserPackage {
    fn verify_file(
        &self,
        path: &Path,
        hash: &str,
        description: &str,
        expected_size: Option<u64>,
    ) -> io::Result<File> {
        durable::safe(path)?;
        let held = pin_file(path)?;
        let size = held.metadata()?.len();
        require((1..=1 << 30).contains(&size) && expected_size.is_none_or(|n| n == size))?;
        require(digest(&held)? == hash)?;
        verify_pinned(path, PUBLISHER)?;
        let info = VersionInfo::read(path)?;
        require(
            info.string("ProductName")?.trim() == PRODUCT
                && info.string("FileDescription")?.trim() == description
                && info.string("ProductVersion")?.trim() == self.version,
        )?;
        Ok(held)
    }

    pub fn verify_installer(&self, path: &Path) -> io::Result<()> {
        self.verify_file(
            path,
            &self.sha256,
            "Solitaire Collection Setup",
            Some(self.size),
        )
        .map(drop)
    }

    /// Keep the helper pinned through process creation.
    pub fn verify_helper(&self, path: &Path) -> io::Result<File> {
        self.verify_file(path, &self.launcher_sha256, LAUNCHER, None)
    }

    /// None permits an install. Inspection always returns a terminal or pending state.
    pub fn check_selection(
        &self,
        root: &Path,
        registered: Option<&str>,
        inspect: bool,
    ) -> io::Result<Option<SoftwareExit>> {
        use SoftwareExit::*;
        let requested = version(&self.version)?;
        if let Some(value) = registered {
            require(numbered(value))?;
            if version(value)? > requested {
                return Ok(Some(Superseded));
            }
        }
        let matches = registered == Some(self.version.as_str());
        let selection: Selection = match durable::read(&root.join("current.json"), 16384) {
            Ok(bytes) => durable::decode(&bytes)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok((inspect || matches).then_some(Failed));
            }
            Err(e) => return Err(e),
        };
        require(numbered(&selection.version))?;
        if version(&selection.version)? > requested {
            return Ok(Some(Superseded));
        }
        if selection.version != self.version {
            return Ok((inspect || matches).then_some(Reverted));
        }
        require(matches && selection.sha256 == self.game_sha256)?;
        let game = root.join("versions").join(&self.version).join(EXE);
        self.verify_file(&game, &self.game_sha256, PRODUCT, None)?;
        if selection.launcher_pending {
            return Ok(Some(LauncherPending));
        }
        self.verify_helper(&root.join(EXE))?;
        Ok(Some(if selection.confirmed {
            Installed
        } else {
            PendingActivation
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{SoftwareExit::*, *};
    use std::{env, fs, process};

    #[test]
    fn selection_distinguishes_upgrade_rollback_and_incomplete_install() {
        let package = UserPackage {
            product: "solitaire-collection".into(),
            version: "1.4.0".into(),
            sha256: "A".repeat(64),
            size: 1024,
            game_sha256: "B".repeat(64),
            launcher_sha256: "C".repeat(64),
            certificate: String::new(),
            signature: String::new(),
        };
        let root = env::temp_dir().join(format!("rd-selection-{}", process::id()));
        fs::create_dir(&root).unwrap();
        let check = |registered, inspect| package.check_selection(&root, registered, inspect);
        assert_eq!(check(None, false).unwrap(), None);
        assert_eq!(check(Some("1.3.0"), false).unwrap(), None);
        assert_eq!(check(Some("1.4.0"), false).unwrap(), Some(Failed));
        assert_eq!(check(Some("1.10.0"), false).unwrap(), Some(Superseded));
        let marker = root.join("current.json");
        fs::write(&marker, br#"{"Version":"1.3.0"}"#).unwrap();
        assert_eq!(check(None, true).unwrap(), Some(Reverted));
        fs::write(&marker, br#"{"version":"1.4.0","launcherPending":true}"#).unwrap();
        assert_eq!(
            check(Some("1.4.0"), true).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        fs::remove_file(marker).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
