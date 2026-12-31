//! Windows phone authorization and enrollment. Only the user's protected
//! profile can supply private keys. Both desktop paths use the same issuer.
use base64::{Engine, engine::general_purpose::STANDARD};
use rd_controller::phone;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;
use zeroize::Zeroizing;

fn allows(operation: &str) -> bool {
    matches!(
        operation,
        "pair.v2"
            | "connection.candidates"
            | "session.heartbeat"
            | "session.disconnect"
            | "session.end"
            | "status"
            | "system"
            | "processes"
            | "process.info"
            | "network"
            | "services"
            | "events"
            | "history"
            | "monitors"
            | "screen.stream"
            | "screen.refresh"
            | "screen.lock"
            | "screenshot"
            | "ui.input.open"
            | "ui.input"
            | "ui.key"
            | "files"
            | "files.manifest"
            | "files.createDirectories"
            | "file.info"
            | "file.upload"
            | "file.download"
            | "upload.begin"
            | "upload.abort"
            | "clipboard.begin"
            | "clipboard.read"
            | "clipboard.write"
            | "wake.info"
            | "wake"
            | "cancel"
    )
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum Request {
    Verify {
        credential: Value,
        authority: String,
        now: i64,
    },
    Certificate {
        credential: Value,
        authority: String,
        now: i64,
        leaf: String,
        group: String,
        from: i64,
        until: i64,
    },
    Allows {
        operation: String,
    },
    Hash {
        key: String,
    },
    Enroll {
        root: String,
        authority: String,
        signing: String,
        encryption: String,
        relay_url: String,
        group_id: String,
        now: i64,
        receive_only: bool,
        computers: Option<Vec<Value>>,
    },
    Poll {
        result: Value,
    },
    Token {
        result: Value,
    },
    Digits {
        public_key: String,
        encryption_key: String,
        challenge: String,
    },
    Claim {
        code: String,
    },
    Approve {
        expires_unix: i64,
        controller_pairing: bool,
        controller: bool,
        now: i64,
    },
    Confirm {
        result: Value,
        controller: bool,
    },
}

fn command(input: &[u8]) -> Option<Value> {
    use Request::*;
    Some(match serde_json::from_slice(input).ok()? {
        Verify {
            credential,
            authority,
            now,
        } => {
            phone::verify_credential(&credential, &authority, now).ok()?;
            Value::Null
        }
        Certificate {
            credential,
            authority,
            now,
            leaf,
            group,
            from,
            until,
        } => {
            if now < from
                || now >= until
                || credential["publicKey"] != leaf
                || credential["relayBinding"] != group
            {
                return None;
            }
            phone::verify_credential(&credential, &authority, now).ok()?;
            Value::Null
        }
        Allows { operation } => json!(allows(&operation)),
        Hash { key } => json!(format!("{:X}", Sha256::digest(STANDARD.decode(key).ok()?))),
        Enroll {
            root,
            authority,
            signing,
            encryption,
            relay_url,
            group_id,
            now,
            receive_only,
            computers,
        } => {
            let key = crate::identity::admin_key(Path::new(&root), &authority).ok()?;
            phone::seal_for_keys(
                &key.into(),
                (&signing, &encryption),
                &relay_url,
                &group_id,
                now,
                !receive_only,
                computers,
            )
            .ok()?
        }
        Poll { result } => phone::parse_match(result).ok()?,
        Token { result } => json!(phone::invitation(&result).ok()?.0),
        Digits {
            public_key,
            encryption_key,
            challenge,
        } => json!(phone::verification_digits(
            &public_key,
            &encryption_key,
            &challenge
        )),
        Claim { code } => json!(phone::valid_code(&code)),
        Approve {
            expires_unix,
            controller_pairing,
            controller,
            now,
        } => json!(phone::check_role(expires_unix, controller_pairing, controller, now).is_ok()),
        Confirm { result, controller } => {
            json!(result["ok"] == true && (!controller || result["controller"] == true))
        }
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Proof<'a> {
    root: String,
    method: String,
    path: String,
    body: &'a str,
    session_key: Option<&'a str>,
}

fn headers(input: &[u8]) -> Option<Value> {
    let request: Proof<'_> = serde_json::from_slice(input).ok()?;
    let root = Path::new(&request.root);
    if !root.is_absolute() {
        return None;
    }
    let bytes = rd_controller::read_protected(&root.join("identity.pfx.dpapi")).ok()?;
    let device = rd_device_proof::Identity::from_pfx(&bytes).ok()?;
    let body = Zeroizing::new(STANDARD.decode(request.body).ok()?);
    let headers = device
        .headers(&request.method, &request.path, &body, request.session_key)
        .ok()?;
    Some(Value::Object(
        headers
            .into_iter()
            .map(|(key, value)| (key.to_owned(), Value::String(value)))
            .collect(),
    ))
}

/// # Safety
/// The caller lends one JSON request and copies the response synchronously.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_mobile_identity(
    op: i32,
    data: *const u8,
    len: usize,
    emit: extern "system" fn(*const u8, usize) -> i32,
) -> i32 {
    if data.is_null() || !(1..=16 * 1024 * 1024).contains(&len) {
        return 0;
    }
    let input = unsafe { std::slice::from_raw_parts(data, len) };
    let result = match op {
        0 => command(input),
        1 => headers(input),
        _ => None,
    };
    let Some(output) = result.and_then(|v| serde_json::to_vec(&v).ok()) else {
        return 0;
    };
    emit(output.as_ptr(), output.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn phone_is_support_only_and_confirmation_is_role_bound() {
        for op in ["files.manifest", "screen.stream", "session.end"] {
            assert!(allows(op));
        }
        for op in [
            "admin.inspect",
            "setup.network",
            "update.begin",
            "shell.selection",
            "ui.input\0",
        ] {
            assert!(!allows(op));
        }
        assert_eq!(
            phone::verification_digits("phone-signing", "phone-exchange", &"A".repeat(64)),
            "7687"
        );
        assert_eq!(
            command(br#"{"op":"confirm","controller":true,"result":{"ok":true}}"#),
            Some(json!(false))
        );
        assert_eq!(
            command(
                br#"{"op":"confirm","controller":true,"result":{"ok":true,"controller":true}}"#
            ),
            Some(json!(true))
        );
    }
}
