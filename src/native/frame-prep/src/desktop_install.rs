//! Trial desktop installer policy. The signed host supplies trusted resource
//! digests independently of the untrusted build record and owns file handles.
use serde::Deserialize;
use std::collections::BTreeMap;

const VERSION: &str = "0.12.7";

fn pin(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|c| matches!(c, b'0'..=b'9' | b'A'..=b'F'))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    computer: String,
    version: String,
    publisher: String,
    local_trial: bool,
    files: BTreeMap<String, String>,
}

// Deserialize directly, without a Value intermediary. A repeated key in
// either object must fail even if its final value is the expected digest.
#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
struct Payload {
    standby: String,
    tray: String,
    update_job: String,
    updater: String,
    #[serde(flatten)]
    extra: BTreeMap<String, ()>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Build {
    version: String,
    source_commit: String,
    #[serde(rename = "sourceDirty")]
    _source_dirty: bool,
    updater_sha256: String,
    executable_sha256: String,
    desktop_sha256: String,
    local_trial: bool,
    payload_sha256: Payload,
    #[serde(flatten)]
    extra: BTreeMap<String, ()>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Check {
    Package {
        manifest: Manifest,
        publisher: String,
        entries: usize,
        // The installer enumerates its fixed inventory, including codecs.
        // Codec bytes are checked while staging and again before installation.
        expected: BTreeMap<String, Option<String>>,
    },
    Build {
        info: Box<Build>,
        candidate: String,
        desktop: String,
        payload: Payload,
    },
    Rollback {
        image: String,
        embedded: String,
        local: bool,
        updater: bool,
    },
    Backup {
        previous: Option<String>,
        exists: bool,
        actual: Option<String>,
    },
}

impl Check {
    fn valid(self) -> bool {
        match self {
            Self::Package {
                manifest,
                publisher,
                entries,
                expected,
            } => {
                manifest.computer == "PC-PATRICE"
                    && manifest.version == VERSION
                    && manifest.local_trial
                    && manifest.publisher == publisher
                    && expected.len() == 10
                    && entries == expected.len()
                    && manifest.files.len() == expected.len()
                    && expected.iter().all(|(name, digest)| {
                        manifest.files.get(name).is_some_and(|hash| {
                            pin(hash)
                                && match digest {
                                    Some(d) => hash == d,
                                    None => name.starts_with(r"codecs\"),
                                }
                        })
                    })
            }
            Self::Build {
                info,
                candidate,
                desktop,
                payload,
            } => {
                info.version == VERSION
                    && info.local_trial
                    // flatten forces object encoding. Serde structs otherwise
                    // also accept positional arrays with no field names.
                    && info.extra.is_empty() && payload.extra.is_empty()
                    && matches!(info.source_commit.len(), 40 | 64)
                    && info.source_commit.bytes().all(|c| c.is_ascii_hexdigit())
                    && info.executable_sha256 == candidate
                    && info.desktop_sha256 == desktop
                    && info.updater_sha256 == payload.updater
                    && info.payload_sha256 == payload
                    && [&candidate, &desktop, &payload.updater, &payload.update_job, &payload.standby, &payload.tray].iter().all(|h| pin(h))
            }
            Self::Rollback {
                image,
                embedded,
                local,
                updater,
            } => local && updater && pin(&embedded) && image == embedded,
            Self::Backup {
                previous,
                exists,
                actual,
            } => {
                exists == previous.is_some()
                    && previous == actual
                    && actual.as_deref().is_none_or(pin)
            }
        }
    }
}

/// # Safety
/// The synchronous caller lends exactly len readable bytes of UTF-8 JSON.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_desktop_install_check(data: *const u8, len: usize) -> i32 {
    if data.is_null() || len == 0 || len > 1024 * 1024 {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(data, len) };
    i32::from(serde_json::from_slice::<Check>(bytes).is_ok_and(Check::valid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn check(request: &str) -> bool {
        unsafe { rd_desktop_install_check(request.as_ptr(), request.len()) == 1 }
    }

    #[test]
    fn build_requires_named_fields_and_exact_role_pins() {
        let payload = json!({"Standby":"1".repeat(64),"Tray":"2".repeat(64),
            "UpdateJob":"3".repeat(64),"Updater":"4".repeat(64)});
        let info = json!({"version":VERSION, "sourceCommit":"f".repeat(40), "sourceDirty":false,
            "localTrial":true, "payloadSha256":payload, "updaterSha256":payload["Updater"],
            "desktopSha256":"D".repeat(64), "executableSha256":"E".repeat(64)});
        let req = json!({"build":{"info":info, "candidate":info["executableSha256"],
            "desktop":info["desktopSha256"], "payload":payload}});
        let wire = req.to_string();
        assert!(check(&wire));
        assert!(!check(&wire.replace(
            "\"sourceDirty\":",
            "\"sourceDirty\":true,\"sourceDirty\":"
        )));
        assert!(!check(&wire.replace(
            "\"Standby\":",
            &format!("\"Standby\":\"{}\",\"Standby\":", "1".repeat(64))
        )));
        assert!(!check(&wire.replace(&"D".repeat(64), &"d".repeat(64))));
        for field in [
            "localTrial",
            "version",
            "desktopSha256",
            "executableSha256",
            "updaterSha256",
        ] {
            let mut changed = req.clone();
            changed["build"]["info"][field] = json!("unexpected");
            assert!(!check(&changed.to_string()));
        }
        for role in ["Standby", "Tray", "UpdateJob", "Updater", "Extra"] {
            let mut changed = req.clone();
            changed["build"]["info"]["payloadSha256"][role] = info["executableSha256"].clone();
            assert!(!check(&changed.to_string()));
        }
        for (path, bad) in [
            ("/sourceCommit", json!("x".repeat(40))),
            ("/sourceDirty", json!(1)),
            ("/payloadSha256/Standby", payload["Tray"].clone()),
            ("/updaterSha256", payload["UpdateJob"].clone()),
            (
                "/payloadSha256",
                json!([
                    payload["Standby"],
                    payload["Tray"],
                    payload["UpdateJob"],
                    payload["Updater"]
                ]),
            ),
        ] {
            let mut changed = req.clone();
            *changed["build"]["info"].pointer_mut(path).unwrap() = bad;
            assert!(!check(&changed.to_string()));
        }
        let mut extra = req;
        extra["build"]["info"]["unused"] = Value::Null;
        assert!(!check(&extra.to_string()));
    }

    #[test]
    fn package_requires_the_fixed_trial_and_exact_inventory() {
        let hash = "A".repeat(64);
        let mut files = json!({"RemoteDebugger.Desktop.exe":hash, "RemoteDebugger.Tray.exe":hash,
            "RemoteDebugger.FramePrep.dll":hash, "RemoteDebugger.Service.dll":hash, "RemoteDebugger.Notice.dll":hash});
        let mut expected = files.clone();
        for name in [
            "avcodec-63.dll",
            "avutil-61.dll",
            "swscale-10.dll",
            "swresample-7.dll",
            "LICENSE.txt",
        ] {
            let path = format!(r"codecs\{name}");
            files[&path] = json!(hash);
            expected[&path] = Value::Null;
        }
        let manifest = json!({"computer":"PC-PATRICE","version":VERSION,
            "publisher":"test","localTrial":true,"files":files});
        let mut req = json!({"package":{"manifest":manifest,"publisher":"test","expected":expected,"entries":10}});
        assert!(check(&req.to_string()));
        req["package"]["entries"] = json!(11);
        assert!(!check(&req.to_string()));
        req["package"]["entries"] = json!(10);
        for field in ["computer", "version", "publisher", "localTrial"] {
            req["package"]["manifest"][field] = json!("other");
            assert!(!check(&req.to_string()));
            req["package"]["manifest"][field] = manifest[field].clone();
        }
        req["package"]["manifest"]["files"]["RemoteDebugger.Desktop.exe"] = json!("B".repeat(64));
        assert!(!check(&req.to_string()));
        req["package"]["manifest"]["files"] = files;
        req["package"]["manifest"]["files"]["extra"] = json!(hash);
        assert!(!check(&req.to_string()));
    }

    #[test]
    fn rollback_requires_local_slot_and_unchanged_backup() {
        let hash = "A".repeat(64);
        let req = json!({"rollback":{"image":hash,"embedded":hash,"local":true,"updater":true}});
        assert!(check(&req.to_string()));
        for field in ["updater", "local", "image"] {
            let mut bad = req.clone();
            bad["rollback"][field] = if field == "image" {
                json!("B".repeat(64))
            } else {
                json!(false)
            };
            assert!(!check(&bad.to_string()));
        }
        let backup = |previous: Option<&str>, exists: bool, actual: Option<&str>| {
            check(
                &json!({"backup":{"previous":previous,"exists":exists,"actual":actual}})
                    .to_string(),
            )
        };
        assert!(backup(None, false, None));
        assert!(backup(Some(&hash), true, Some(&hash)));
        assert!(!backup(None, true, None));
        assert!(!backup(Some(&hash), false, None));
        assert!(!backup(Some(&hash), true, Some(&"B".repeat(64))));
    }
}
