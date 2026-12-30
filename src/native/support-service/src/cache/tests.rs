use super::*;
use std::{
    fs::{File, FileTimes},
    os::windows::fs::{FileTimesExt, OpenOptionsExt},
    time::{Duration, SystemTime},
};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

fn id(c: char) -> String {
    format!("{}=", c.to_string().repeat(31))
}

#[test]
fn managed_summary_preserves_rollback_across_restarts() {
    let old = format!(
        r#"{{"sha256":"{}","name":"{}","previous":"{}","system":{{"removed":1,"bytes":42,"remaining":2}},"users":{{"removed":0,"bytes":0,"remaining":0}}}}"#,
        "A".repeat(64),
        id('b'),
        id('a')
    );
    assert_eq!(rollback(Some(&old), &id('b')).unwrap(), Some(id('a')));
    assert_eq!(rollback(Some(&old), &id('c')).unwrap(), Some(id('b')));
    assert!(rollback(Some("{"), &id('c')).is_err());
    assert!(bundle_id(&id('+')));
    assert!(!bundle_id(&id('-')));
    assert!(!bundle_id(&id('\\')));
}

fn copy(cache: &Path, c: char, age: u64) -> PathBuf {
    let dir = cache.join(id(c));
    fs::create_dir_all(&dir).unwrap();
    for (dll, fallback) in LIBRARIES {
        if fallback.is_none() {
            fs::write(dir.join(dll), b"native").unwrap();
        }
    }
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1700000000 + age * 60);
    File::options()
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(&dir)
        .unwrap()
        .set_times(FileTimes::new().set_created(time))
        .unwrap();
    dir
}

#[test]
fn only_known_unlocked_bundles_older_than_each_current_are_removed() {
    // All operations are confined to a fresh directory in this crate's build area.
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    fs::create_dir_all(&base).unwrap();
    let root = base.join(format!("cache-test-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let system = root.join("SystemTemp");
    let user = root.join("Profile");
    let cache = user.join(r".net\RemoteDebugger");
    copy(&system.join(".net").join(SERVICE), 'z', 20);
    let stale = copy(&cache, 'a', 1);
    let locked = copy(&cache, 'b', 2);
    let unknown = copy(&cache, 'c', 3);
    let wrong = copy(&cache, 'd', 4);
    let linked = copy(&cache, 'e', 5);
    let prior = copy(&cache, 'f', 6);
    let recent = copy(&cache, 'g', 7);
    let current = copy(&cache, 'z', 8);
    let newer = copy(&cache, 'h', 9);
    let other = copy(&user.join(r".net\RemoteDebugger.Other"), 'a', 1);
    let dll = "wpfgfx_cor3.dll";
    let busy = File::open(locked.join(dll)).unwrap();
    fs::write(unknown.join("other.txt"), b"").unwrap();
    fs::write(wrong.join(dll), b"wrong").unwrap();
    // Some Windows sandboxes forbid creating hard links. In that case exercise
    // the same all-or-nothing check with an unexpected subdirectory.
    if let Err(error) = fs::hard_link(linked.join(dll), root.join("outside.dll")) {
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        fs::create_dir(linked.join("subdir")).unwrap();
    }
    File::create(stale.join("swresample-7.dll"))
        .unwrap()
        .set_len(738816)
        .unwrap();

    let active_id = id('z');
    let active = Active::open(&system, &active_id).unwrap();
    let result = active.sweep(&[user.clone(), user], Some(&id('f')));
    assert_eq!(
        result,
        Sweep {
            removed: 2,
            bytes: 738816 + 60,
            remaining: 7
        }
    );
    assert!(!stale.exists() && !recent.exists());
    for dir in [
        &locked, &unknown, &wrong, &linked, &prior, &current, &newer, &other,
    ] {
        assert!(dir.join("PenImc_cor3.dll").is_file() && dir.join(dll).is_file());
    }
    drop(busy);
    // With no recorded rollback in this cache, keep the newest older extraction.
    let retry = active.prune(&cache, None).unwrap();
    assert_eq!(retry.removed, 1);
    assert!(!locked.exists() && prior.exists());
    drop(active);
    assert_eq!(root.parent(), Some(base.as_path()));
    fs::remove_dir_all(root).unwrap();
}
