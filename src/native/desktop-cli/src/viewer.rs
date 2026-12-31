//! A viewer's peer authenticates the executable that paired. Only a pinned
//! sibling image may receive a request, and the child must never forward it.
use crate::{attached, call, console, output, snapshot_options, worker};
use rd_controller::Controller;
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
    process::Command,
};

const BOUND: &str = "--viewer-grant";

enum Request<'a> {
    Connected,
    Worker,
    Diagnostic(&'a str),
    Screenshot(&'a str, i32),
}

fn request(args: &[String]) -> Option<Request<'_>> {
    let (verb, tail) = args.split_first()?;
    let valid = |path: &str| !path.is_empty() && !path.starts_with("--");
    match (verb.as_str(), tail) {
        ("connected", [flag]) if flag == "--worker" => Some(Request::Worker),
        ("connected", [flag, path]) if flag == "--request" && valid(path) => {
            Some(Request::Connected)
        }
        ("connected", [flag, path, monitor] | [monitor, flag, path])
            if flag == "--request" && path == "-" && monitor == "--cancel-on-stdin-close" =>
        {
            Some(Request::Connected)
        }
        ("call", [flag, path]) if flag == "--request" && valid(path) => {
            Some(Request::Diagnostic(path))
        }
        ("screenshot", tail) => {
            snapshot_options(tail).map(|(path, index)| Request::Screenshot(path, index))
        }
        _ => None,
    }
}

fn bound(root: &Path, id: &str, args: &[String]) -> io::Result<i32> {
    let command = request(args).ok_or(io::ErrorKind::InvalidInput)?;
    if Controller::native_connection_id(root)?.as_deref() != Some(id) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let result = match command {
        Request::Worker => return Ok(worker::bound(root, id)),
        Request::Connected => {
            // Local requests use the existing same-image workspace pipe. Never
            // wake a replacement owner or retry through a standalone grant.
            return Ok(rd_local_api::run_connected_with_fallback(
                args,
                || false,
                |request, cancel| {
                    attached::connected_for(&request, root, &cancel, Some(id))
                        .unwrap_or_else(|| Err(io::ErrorKind::Unsupported.into()))
                },
            ));
        }
        Request::Diagnostic(path) => call::run(root, path, id),
        Request::Screenshot(file, monitor) => attached::screenshot(root, id, file, monitor),
    };
    Ok(emit(result))
}

fn emit(result: io::Result<(serde_json::Value, i32)>) -> i32 {
    let (code, text) = output(result);
    if console::write(&text) { code } else { 2 }
}

/// Caller verifies the fixed sibling's installation, publisher and expected
/// hash. Its file handle stays locked until this single invocation completes.
pub fn route<T>(
    args: &[String],
    root: &Path,
    workspace: impl FnOnce(&Path) -> io::Result<T>,
    pin: impl FnOnce(&T, &str) -> io::Result<(PathBuf, File)>,
) -> Option<i32> {
    let [prefix, tail @ ..] = args else {
        return None;
    };
    if prefix != "cli" {
        return None;
    }
    if tail.first().is_some_and(|s| s == BOUND) {
        let [_, id, rest @ ..] = tail else {
            return Some(2);
        };
        let result = workspace(root).and_then(|_owner| bound(root, id, rest));
        return Some(result.unwrap_or_else(|e| emit(Err(e))));
    }
    request(tail)?;
    // Missing or unreadable grants remain with the normal dispatcher. Local
    // status and reports do not depend on a working remote grant.
    let (image, id) = Controller::native_viewer(root).ok().flatten()?;
    match rd_controller::executable_hash() {
        Ok(hash) if hash == image => return None,
        Ok(_) => {}
        Err(error) => return Some(emit(Err(error))),
    }
    let run = || -> io::Result<i32> {
        let owner = workspace(root)?;
        let (path, _held) = pin(&owner, &image)?;
        let status = Command::new(path)
            .args(["cli", BOUND, &id])
            .args(tail)
            .status()?;
        Ok(status.code().unwrap_or(2))
    };
    Some(run().unwrap_or_else(|e| emit(Err(e))))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_unscoped_viewer_commands_can_be_forwarded_and_never_twice() {
        let args = |s: &str| s.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        for line in [
            "connected --worker",
            "connected --request - --cancel-on-stdin-close",
            "connected --cancel-on-stdin-close --request -",
            "call --request -",
            "screenshot --file a.jpg --monitor -1",
        ] {
            assert!(request(&args(line)).is_some());
        }
        for line in [
            "connected --request - --connection other",
            "connected --worker --data-root scope",
            "call --request - --loopback-only",
            "upload --file a",
            "sync",
            "platform-provision",
            "--viewer-grant stale connected --worker",
        ] {
            assert!(request(&args(line)).is_none());
        }
        let root = std::env::temp_dir().join(rd_local_api::identifier().unwrap());
        let command = args("cli --viewer-grant stale connected --worker");
        assert!(bound(&root, &command[2], &command[3..]).is_err());
    }
}
