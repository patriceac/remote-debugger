//! Existing read-only diagnostics. The receiver verifies the live grant and
//! this adapter additionally requires the ordinary interactive user token.
use crate::{diagnostics, resources, ui_job, user_context};
use serde_json::{Value, json};
use std::{io, path::Path};

fn pid(args: &Value, optional: bool) -> io::Result<u32> {
    if optional && args.get("pid").is_none() {
        return Ok(0);
    }
    args["pid"]
        .as_u64()
        .filter(|n| (*n > 0 || optional) && *n <= i32::MAX as u64)
        .map(|n| n as u32)
        .ok_or(io::ErrorKind::InvalidInput.into())
}

pub(super) fn read(
    root: &Path,
    operation: &str,
    args: &Value,
    current: impl Fn() -> bool,
) -> io::Result<Value> {
    if !current() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    if !root.is_absolute() || user_context::standard_sid().is_none() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let value = match operation {
        "system" => resources::system(&current),
        "processes" => resources::processes(root, &current),
        "process.info" => resources::process_info(pid(args, false)?, &current),
        "network" | "services" | "events" => diagnostics::read(operation, args, &current),
        "windows" => diagnostics::windows(pid(args, true)? as i32, &current),
        "history" => super::history::read(root, &current),
        "wake.info" => diagnostics::adapters::wake(&current),
        "connection.candidates" => diagnostics::adapters::candidates(super::PORT, &current),
        "ui.inspect" => ui_job::run(
            root,
            "ui.inspect",
            &json!({"pid":pid(args,false)?}),
            &current,
        ),
        _ => Err(io::ErrorKind::Unsupported.into()),
    }?;
    if !current() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancelled_or_out_of_range_requests_stop_before_diagnostics() {
        assert!(read(Path::new("."), "history", &Value::Null, || false).is_err());
        assert!(pid(&json!({"pid":-1}), true).is_err());
        assert!(pid(&json!({"pid":0}), false).is_err());
        assert_eq!(pid(&json!({}), true).unwrap(), 0);
    }
}
