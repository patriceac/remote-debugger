//! Read-only catalog requests. Mutations and review stay with the signed client.
#[path = "winget.rs"]
mod winget;
use rd_controller::catalog::{self, label};
use serde_json::{Value, json};
use std::{
    io,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};

static CANCELLED: AtomicBool = AtomicBool::new(false);
unsafe extern "system" fn interrupt(event: u32) -> i32 {
    if matches!(event, CTRL_BREAK_EVENT | CTRL_C_EVENT) {
        CANCELLED.store(true, Ordering::Release);
        return 1;
    }
    0
}

pub(super) fn run(args: &[String], root: &Path) -> Option<io::Result<(Value, i32)>> {
    let query = match args {
        [_, verb] if verb == "catalog-list" => None,
        [_, verb] if verb == "catalog-search" => Some(""),
        [_, verb, flag, value]
            if verb == "catalog-search" && flag == "--query" && !value.starts_with("--") =>
        {
            Some(value.as_str())
        }
        _ => return None,
    };
    Some((|| {
        let profile = catalog::authorize(root)?;
        CANCELLED.store(false, Ordering::Release);
        let installed = unsafe { SetConsoleCtrlHandler(Some(interrupt), 1) } != 0;
        let cancelled = || CANCELLED.load(Ordering::Acquire);
        let result = match query {
            Some(text) => {
                winget::search(text, &cancelled).map(|results| json!({"ok":true,"results":results}))
            }
            None => catalog::list_command(profile, &cancelled),
        };
        if installed {
            unsafe {
                SetConsoleCtrlHandler(Some(interrupt), 0);
            }
        }
        Ok((result?, 0))
    })())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_require_authority_and_do_not_claim_review_or_mutations() {
        for verb in [
            "catalog-list",
            "catalog-search",
            "catalog-review",
            "catalog-add",
            "catalog-remove",
        ] {
            let args = ["cli".to_owned(), verb.to_owned()];
            let response = run(&args, Path::new(""));
            if matches!(verb, "catalog-list" | "catalog-search") {
                assert_eq!(
                    response.unwrap().unwrap_err().kind(),
                    io::ErrorKind::PermissionDenied
                );
            } else {
                assert!(response.is_none());
            }
        }
    }
}
