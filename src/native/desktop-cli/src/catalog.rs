//! Read-only catalog requests. Mutations and review stay with the signed client.
#[path = "../../update-job/src/catalog/entry.rs"]
mod entry;
#[path = "winget.rs"]
mod winget;
use entry::{Entry, label};
use p256::ecdsa::VerifyingKey;
use rd_controller::Controller;
use serde_json::{Value, json};
use std::{
    io,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};

const ENROLL: &str = "Only an enrolled controller can discover or support another device.";

fn verified(data: &[u8], key: &VerifyingKey) -> io::Result<Value> {
    let mut entries: Vec<Entry> = serde_json::from_slice(data)?;
    for item in &mut entries {
        item.verify(key)?;
        item.signature.clear();
    }
    Ok(json!({"ok":true,"entries":entries}))
}

fn list(controller: &Controller) -> io::Result<Value> {
    let key = entry::authority()?;
    let data = controller.signed_catalog()?;
    verified(&data, &key)
}

static CANCELLED: AtomicBool = AtomicBool::new(false);
unsafe extern "system" fn interrupt(event: u32) -> i32 {
    if matches!(event, CTRL_BREAK_EVENT | CTRL_C_EVENT) {
        CANCELLED.store(true, Ordering::Release);
        return 1;
    }
    0
}

fn search(query: &str) -> io::Result<Value> {
    CANCELLED.store(false, Ordering::Release);
    let installed = unsafe { SetConsoleCtrlHandler(Some(interrupt), 1) } != 0;
    let results = winget::search(query, &|| CANCELLED.load(Ordering::Acquire));
    if installed {
        unsafe {
            SetConsoleCtrlHandler(Some(interrupt), 0);
        }
    }
    Ok(json!({"ok":true,"results":results?}))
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
        let denied = || io::Error::new(io::ErrorKind::PermissionDenied, ENROLL);
        let profile = if root.join("internet.dpapi").try_exists()? {
            Some(Controller::open(root).map_err(|_| denied())?)
        } else if rd_controller::is_admin(root) {
            None
        } else {
            return Err(denied());
        };
        let result =
            match query {
                Some(text) => search(text)?,
                None => list(profile.as_ref().ok_or_else(|| {
                    io::Error::other("Private Windows maintenance is unavailable.")
                })?)?,
            };
        Ok((result, 0))
    })())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use entry::display_label;
    use p256::ecdsa::{Signature, SigningKey, signature::Signer};

    #[test]
    fn catalog_requires_valid_metadata_and_signatures_on_every_record() {
        let mut row = json!({
            "id":format!("app-{}","a".repeat(64)), "name":"Test App", "version":"2.3.4-beta",
            "kind":"msi", "source":"winget", "wingetId":"Example.App",
            "publisher":"Vendor", "publisherSha256":"B".repeat(64), "sha256":"A".repeat(64),
            "size":42, "signature":""
        });
        let item: Entry = serde_json::from_value(row.clone()).unwrap();
        let key = SigningKey::from_slice(&[0x42; 32]).unwrap();
        let message = item.message().unwrap();
        assert_eq!(
            message,
            format!(
                "RemoteDebugger.Catalog.v1|app-{}|Test App|2.3.4-beta|msi|winget|Example.App|Vendor|{}|{}|42",
                "a".repeat(64),
                "B".repeat(64),
                "A".repeat(64)
            )
        );
        let signature: Signature = key.sign(message.as_bytes());
        row["signature"] = STANDARD.encode(signature.to_bytes()).into();
        let good = serde_json::to_vec(&[&row]).unwrap();
        let result = verified(&good, key.verifying_key()).unwrap();
        assert_eq!(result["entries"][0]["signature"], "");
        assert_eq!(result["entries"][0]["wingetId"], "Example.App");
        let mut changed = row.clone();
        changed["size"] = 43.into();
        assert!(
            verified(
                &serde_json::to_vec(&[row, changed]).unwrap(),
                key.verifying_key()
            )
            .is_err()
        );
        assert!(!display_label("App\u{202e}exe"));
        assert!(!display_label("Vendor|Other"));
    }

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
