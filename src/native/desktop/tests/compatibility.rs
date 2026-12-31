//! Packaged Windows assets and persisted preferences from existing installations.
use rd_desktop::preferences::{Language, Preferences, Theme, ViewerPreferences};
use sha2::{Digest, Sha256};
use std::fs;

#[test]
fn application_artwork_covers_windows_shell_sizes() {
    let ico = include_bytes!("../../assets/RemoteDebugger.ico");
    assert_eq!(&ico[..4], &[0, 0, 1, 0]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let sizes: Vec<_> = ico[6..6 + count * 16]
        .as_chunks::<16>()
        .0
        .iter()
        .map(|entry| {
            assert_eq!(entry[0], entry[1]);
            let len = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
            let offset = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
            assert!(len > 0 && offset >= 6 + count * 16 && offset + len <= ico.len());
            if entry[0] == 0 {
                256
            } else {
                u16::from(entry[0])
            }
        })
        .collect();
    for size in [16, 20, 24, 32, 40, 48, 64, 96, 128, 256] {
        assert!(sizes.contains(&size))
    }
    let png = include_bytes!("../../assets/RemoteDebugger.png");
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(&png[16..20], &png[20..24]);
    assert!(u32::from_be_bytes(png[16..20].try_into().unwrap()) >= 1024);
    assert_eq!(png[25], 6);
}

#[test]
fn compiled_translations_preserve_every_key_and_format_argument() {
    let table: &[(&str, [&str; 3])] = include!(concat!(env!("OUT_DIR"), "/strings.rs"));
    fn slots(value: &str) -> Vec<&str> {
        let mut result: Vec<_> = value
            .split('{')
            .skip(1)
            .map(|field| {
                let (slot, _) = field.split_once('}').unwrap();
                assert!(slot.starts_with(|c: char| c.is_ascii_digit()));
                slot
            })
            .collect();
        result.sort_unstable();
        result
    }
    for (key, labels) in table {
        for (locale, label) in [Language::English, Language::French, Language::Spanish]
            .into_iter()
            .zip(labels)
        {
            assert!(!label.trim().is_empty(), "{locale:?}/{key}");
            assert_eq!(slots(label), slots(labels[0]), "{locale:?}/{key}");
            assert_eq!(locale.lookup(key), Some(*label));
        }
    }
    for (region, caption) in [
        ("en-GB", "Give control"),
        ("fr-CA", "Donner le contrôle"),
        ("es-MX", "Ceder el control"),
    ] {
        assert_eq!(Language::from_code(region).text("GiveControl"), caption);
    }
}

#[test]
fn preferences_keep_device_isolation_and_unknown_values_use_safe_defaults() {
    let root = std::env::temp_dir().join(format!("rd-compat-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let first = ViewerPreferences {
        control: false,
        clipboard: true,
        relay_economy: false,
    };
    let second = ViewerPreferences {
        clipboard: false,
        ..Default::default()
    };
    first.save(&root, "device-a").unwrap();
    second.save(&root, "device-b").unwrap();
    assert_eq!(ViewerPreferences::load(&root, "DEVICE-A"), first);
    assert_eq!(ViewerPreferences::load(&root, "device-b"), second);
    assert_eq!(
        ViewerPreferences::load(&root, "new"),
        ViewerPreferences::default()
    );
    let key = Sha256::digest(b"DEVICE-B");
    fs::write(
        root.join("viewer-preferences")
            .join(format!("{key:X}.json")),
        b"{",
    )
    .unwrap();
    assert_eq!(
        ViewerPreferences::load(&root, "device-b"),
        ViewerPreferences::default()
    );
    fs::write(root.join("language.json"), br#"{"Language":"unknown"}"#).unwrap();
    fs::write(root.join("theme.txt"), b"unknown").unwrap();
    let values = Preferences::load(&root);
    assert_eq!(values.language, Language::System);
    assert_eq!(values.theme, Theme::System);
    fs::remove_dir_all(root).unwrap();
}
