//! Give control writes the existing per-user opt-in. The registered broker
//! client only synchronizes that saved choice with the Windows service.
use crate::{installed::Installed, preferences::write_file, presence};
use rd_controller::Controller;
use std::{
    io::{self, Read},
    path::Path,
    process::{Command, Stdio},
};

pub fn change(
    root: &Path,
    previous: bool,
    image: &Installed,
    controller: &Controller,
) -> io::Result<()> {
    // checked_install already verified the profile root and user session.
    controller.check_role()?;
    apply(root, previous, || {
        let mut child = Command::new(&image.path)
            .arg("--sync-support-preference")
            .current_dir(image.path.parent().ok_or(io::ErrorKind::InvalidInput)?)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        // Keep the pipe open for the host to verify our Windows process ID.
        // No setting, path or credentials are sent through it.
        let _channel = child.stdin.take();
        if child.wait()?.success() {
            Ok(())
        } else {
            Err(io::ErrorKind::PermissionDenied.into())
        }
    })
}

fn apply(root: &Path, previous: bool, sync: impl Fn() -> io::Result<()>) -> io::Result<()> {
    if presence::support_preference(root) != previous {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let path = root.join("support-enabled.json");
    let save = |enabled| {
        let value = serde_json::json!({"Enabled": enabled}).to_string();
        write_file(path.clone(), value.as_bytes())?;
        // Hold the exact choice against replacement until the broker replies.
        let mut pin = rd_update_job::pin_file(&path)?;
        let mut actual = Vec::new();
        (&mut pin)
            .take(value.len() as u64 + 1)
            .read_to_end(&mut actual)?;
        if actual != value.as_bytes() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        sync()
    };
    if let Err(error) = save(!previous) {
        // A lost reply may follow a successful enable. Always converge on off,
        // including when the original request was to disable incoming support.
        let _ = save(false);
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_sync_rolls_back_enable_and_never_undoes_disable() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let saved = || presence::support_preference(&root);
        let fail = || Err(io::Error::other("broker unavailable"));
        assert!(apply(&root, false, fail).is_err());
        assert!(!saved());
        apply(&root, false, || Ok(())).unwrap();
        assert!(saved());
        assert!(apply(&root, false, || panic!("stale click")).is_err());
        assert!(apply(&root, true, fail).is_err());
        assert!(!saved());
        std::fs::remove_file(root.join("support-enabled.json")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
