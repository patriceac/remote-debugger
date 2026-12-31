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
    #[serde(deserialize_with = "unique_files")]
    files: BTreeMap<String, String>,
}

fn unique_files<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    struct Files;
    impl<'de> serde::de::Visitor<'de> for Files {
        type Value = BTreeMap<String, String>;
        fn expecting(&self, out: &mut std::fmt::Formatter) -> std::fmt::Result {
            out.write_str("a unique map of desktop resource names")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut values: A,
        ) -> Result<Self::Value, A::Error> {
            let mut files = BTreeMap::new();
            while let Some((name, hash)) = values.next_entry()? {
                if files.insert(name, hash).is_some() {
                    return Err(serde::de::Error::custom("duplicate desktop resource"));
                }
            }
            Ok(files)
        }
    }
    input.deserialize_map(Files)
}

pub(super) fn manifest(bytes: &[u8], publisher: &str) -> Option<BTreeMap<String, String>> {
    let manifest: Manifest = serde_json::from_slice(bytes).ok()?;
    (manifest.computer == "PC-PATRICE"
        && manifest.version == VERSION
        && manifest.local_trial
        && manifest.publisher == publisher
        && manifest.files.len() == 9
        && manifest.files.values().all(|hash| pin(hash)))
    .then_some(manifest.files)
}

pub(super) fn package(
    bytes: &[u8],
    publisher: &str,
    expected: BTreeMap<String, String>,
) -> Option<BTreeMap<String, String>> {
    let files = manifest(bytes, publisher)?;
    (files == expected).then_some(files)
}

pub(super) fn build(bytes: &[u8], candidate: &str, desktop: &str, payload: [String; 4]) -> bool {
    // The packaged host signs the same build-time revision into ProductVersion.
    let Some(revision) = option_env!("RD_SOURCE_COMMIT") else {
        return false;
    };
    build_at(bytes, candidate, desktop, payload, revision)
}

fn build_at(
    bytes: &[u8],
    candidate: &str,
    desktop: &str,
    [standby, tray, update_job, updater]: [String; 4],
    revision: &str,
) -> bool {
    let Ok(info) = serde_json::from_slice::<Build>(bytes) else {
        return false;
    };
    let payload = Payload {
        standby,
        tray,
        update_job,
        updater,
        extra: BTreeMap::new(),
    };
    info.version == VERSION
        && info.local_trial
        // Flatten requires a named object, rejecting positional arrays.
        && info.extra.is_empty()
        && matches!(info.source_commit.len(), 40 | 64)
        && info.source_commit.bytes().all(|c| c.is_ascii_hexdigit())
        && info.source_commit == revision
        && info.executable_sha256 == candidate
        && info.desktop_sha256 == desktop
        && info.updater_sha256 == payload.updater
        && info.payload_sha256 == payload
        && [candidate, desktop, &payload.updater, &payload.update_job, &payload.standby, &payload.tray].iter().all(|h| pin(h))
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn build_requires_named_fields_and_exact_role_pins() {
        let payload = json!({"Standby":"1".repeat(64),"Tray":"2".repeat(64),
            "UpdateJob":"3".repeat(64),"Updater":"4".repeat(64)});
        let info = json!({"version":VERSION, "sourceCommit":"f".repeat(40), "sourceDirty":false,
            "localTrial":true, "payloadSha256":payload, "updaterSha256":payload["Updater"],
            "desktopSha256":"D".repeat(64), "executableSha256":"E".repeat(64)});
        let check = |wire: &str| {
            build_at(
                wire.as_bytes(),
                &"E".repeat(64),
                &"D".repeat(64),
                ["1", "2", "3", "4"].map(|v| v.repeat(64)),
                &"f".repeat(40),
            )
        };
        let wire = info.to_string();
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
            let mut changed = info.clone();
            changed[field] = json!("unexpected");
            assert!(!check(&changed.to_string()));
        }
        for role in ["Standby", "Tray", "UpdateJob", "Updater", "Extra"] {
            let mut changed = info.clone();
            changed["payloadSha256"][role] = info["executableSha256"].clone();
            assert!(!check(&changed.to_string()));
        }
        for (path, bad) in [
            ("/sourceCommit", json!("x".repeat(40))),
            ("/sourceCommit", json!("a".repeat(40))),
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
            let mut changed = info.clone();
            *changed.pointer_mut(path).unwrap() = bad;
            assert!(!check(&changed.to_string()));
        }
        let mut extra = info;
        extra["unused"] = Value::Null;
        assert!(!check(&extra.to_string()));
    }

    #[test]
    fn package_requires_the_fixed_trial_and_exact_inventory() {
        let hash = "A".repeat(64);
        let mut files = json!({"RemoteDebugger.Desktop.exe":hash, "RemoteDebugger.Tray.exe":hash,
            "RemoteDebugger.FramePrep.dll":hash, "RemoteDebugger.Notice.dll":hash});
        for name in [
            "avcodec-63.dll",
            "avutil-61.dll",
            "swscale-10.dll",
            "swresample-7.dll",
            "LICENSE.txt",
        ] {
            files[format!(r"codecs\{name}")] = json!(hash);
        }
        let info = json!({"computer":"PC-PATRICE","version":VERSION,
            "publisher":"test","localTrial":true,"files":files});
        let expected: BTreeMap<String, String> = serde_json::from_value(files).unwrap();
        let check = |wire: &str| package(wire.as_bytes(), "test", expected.clone()).is_some();
        let wire = info.to_string();
        assert!(check(&wire));
        assert!(!check(&wire.replace(
            "\"RemoteDebugger.Tray.exe\":",
            &format!("\"RemoteDebugger.Tray.exe\":\"{hash}\",\"RemoteDebugger.Tray.exe\":")
        )));
        for field in ["computer", "version", "publisher", "localTrial"] {
            let mut changed = info.clone();
            changed[field] = json!("other");
            assert!(!check(&changed.to_string()));
        }
        let mut changed = info.clone();
        changed["files"]["RemoteDebugger.Desktop.exe"] = json!("B".repeat(64));
        assert!(!check(&changed.to_string()));
        let mut extra = info;
        extra["files"]["RemoteDebugger.Service.dll"] = json!(hash);
        assert!(!check(&extra.to_string()));
    }
}
