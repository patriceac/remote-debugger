use super::*;
use serde_json::{Value, json};

fn manifest_pair() -> (Value, Value) {
    let hash = "A".repeat(64);
    let build = json!({
        "version": VERSION, "sourceCommit": "1".repeat(40), "sourceDirty": false,
        "executableSha256": hash, "updaterSha256": hash, "desktopSha256": hash, "localTrial": true,
        "payloadSha256": {"Standby": hash, "Tray": hash, "Updater": hash, "UpdateJob": hash}
    });
    let mut native = json!({
        "computer": "PC-PATRICE", "version": VERSION, "localTrial": true, "publisher": PUBLISHER,
        "pairedSha256": hash, "files": {"RemoteDebugger.Desktop.exe": hash, "RemoteDebugger.Tray.exe": hash,
            "RemoteDebugger.Notice.dll": hash, "RemoteDebugger.FramePrep.dll": "F".repeat(64)}
    });
    for (name, pin) in CODECS {
        native["files"][format!(r"codecs\{name}")] = json!(pin);
    }
    (build, native)
}

#[test]
fn manifests_reject_unbound_pins_wrong_machine_and_unknown_keys() {
    let (build, native) = manifest_pair();
    let valid = |b: &Value, n: &Value| -> io::Result<()> {
        let b: Build = serde_json::from_value(b.clone())?;
        b.candidate(&serde_json::from_value(n.clone())?).map(drop)
    };
    assert!(valid(&build, &native).is_ok());
    let pins: Native = serde_json::from_value(native.clone()).unwrap();
    let candidate: Build = serde_json::from_value(build.clone()).unwrap();
    assert!(candidate.check_revision(Some(&"1".repeat(40))).is_ok());
    assert!(candidate.check_revision(Some(&"2".repeat(40))).is_err());
    assert!(candidate.check_revision(None).is_err());
    let (_, notice, frame_prep) = candidate.candidate(&pins).unwrap();
    assert_eq!(notice, "A".repeat(64));
    assert_eq!(frame_prep, "F".repeat(64));
    let mut stale = native.clone();
    stale["files"][LEGACY_SERVICE] = json!("C".repeat(64));
    assert!(valid(&build, &stale).is_err());
    for pointer in [
        "/executableSha256",
        "/updaterSha256",
        "/desktopSha256",
        "/payloadSha256/Tray",
        "/localTrial",
        "/version",
        "/sourceCommit",
    ] {
        let mut b = build.clone();
        *b.pointer_mut(pointer).unwrap() = json!("invalid");
        assert!(valid(&b, &native).is_err(), "{pointer}");
    }
    for pointer in [
        "/computer",
        "/publisher",
        "/localTrial",
        "/files/RemoteDebugger.Tray.exe",
        r"/files/codecs\avutil-61.dll",
        r"/files/codecs\LICENSE.txt",
    ] {
        let mut n = native.clone();
        *n.pointer_mut(pointer).unwrap() = json!("B".repeat(64));
        assert!(valid(&build, &n).is_err(), "{pointer}");
    }
    for dll in [NOTICE, FRAME_PREP] {
        let mut old = native.clone();
        old["files"].as_object_mut().unwrap().remove(dll);
        assert!(valid(&build, &old).is_err());
        old["files"][dll] = json!("invalid");
        assert!(valid(&build, &old).is_err());
    }
    let mut other = native;
    other["files"]["..\\file"] = json!("A".repeat(64));
    assert!(valid(&build, &other).is_err());
    let duplicate = format!(r#"{{"version":"0.12.7",{}"#, &build.to_string()[1..]);
    assert!(serde_json::from_str::<Build>(&duplicate).is_err());
}

#[test]
fn rejects_unsigned_or_escaping_input() {
    let exe = env::current_exe().unwrap();
    assert!(image(&exe, "Host", None, None).is_err());
    assert!(image(&exe, "Service", None, None).is_err());
    assert!(local(Path::new(r"\\server\share\file")).is_err());
    assert!(local(Path::new(r"C:\trial\..\other")).is_err());
}

#[test]
#[ignore = "requires existing signed offline staged files, never reads the installation"]
fn signed_release_and_payload_files() -> io::Result<()> {
    let root = PathBuf::from(
        env::var_os("RD_TEST_TRIAL_STAGE").expect("Set RD_TEST_TRIAL_STAGE to the signed stage"),
    );
    let build: Build = manifest::read(&root.join(r"guarded\release\build-info.json"))?;
    verify_files(&root, &build, false)?;
    let scheduler = root.join(r"guarded\payload\RemoteDebugger.Updater.exe");
    assert!(image(&scheduler, "UpdateJob", None, None).is_err());
    assert!(image(&scheduler, "Notice", None, None).is_err());
    assert!(image(&scheduler, "FramePrep", None, None).is_err());
    assert!(image(&scheduler, "Service", None, None).is_err());
    assert!(image(&scheduler, "Updater", None, Some(&"0".repeat(64))).is_err());
    Ok(())
}
