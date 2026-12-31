//! Both the receiver and service defer startup during a replacement.
use super::broker_call;
use rd_update_job::{file_version, storage::Paths};
use serde_json::json;
use std::io;

pub(crate) fn update_pending(paths: &Paths) -> io::Result<bool> {
    Ok(paths.support.join("pending-update.json").try_exists()?
        || paths.install.join("applying.json").try_exists()?
        || paths.install.join("removing").try_exists()?)
}

pub(crate) fn replacement_pending() -> io::Result<bool> {
    let paths = Paths::system()?;
    if std::env::args_os().any(|arg| arg == "--update-transaction") || update_pending(&paths)? {
        return Ok(true);
    }
    if !paths.broker().try_exists()? || file_version(paths.broker())? == file_version(paths.app())?
    {
        return Ok(false);
    }
    // An unreachable old broker cannot confirm that startup is safe.
    Ok(
        match broker_call("update.status", json!({}), 8, &|| false) {
            Err(_) => true,
            Ok(report) => matches!(
                report["state"].as_str(),
                Some("Replacing" | "AwaitingStartupHealth" | "RunningPendingRemoteHealth")
            ),
        },
    )
}
