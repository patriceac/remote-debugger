use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::RECT,
    Globalization::GetUserDefaultUILanguage,
    Graphics::Gdi::*,
    System::Registry::*,
    UI::{Accessibility::HIGHCONTRASTW, WindowsAndMessaging::*},
};
use windows_sys::core::w;

static STRINGS: &[(&str, [&str; 3])] = include!(concat!(env!("OUT_DIR"), "/strings.rs"));
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Language {
    #[default]
    System,
    English,
    French,
    Spanish,
}
impl Language {
    pub fn from_code(value: &str) -> Self {
        match value
            .split(['-', '_'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "fr" => Self::French,
            "es" => Self::Spanish,
            "en" => Self::English,
            _ => Self::System,
        }
    }
    pub fn code(self) -> Option<&'static str> {
        match self {
            Self::System => None,
            Self::English => Some("en"),
            Self::French => Some("fr"),
            Self::Spanish => Some("es"),
        }
    }
    pub fn resolved(self) -> Self {
        if self != Self::System {
            return self;
        }
        match unsafe { GetUserDefaultUILanguage() } & 0x3ff {
            0x0c => Self::French,
            0x0a => Self::Spanish,
            _ => Self::English,
        }
    }
    pub fn lookup(self, key: &str) -> Option<&'static str> {
        let i = match self.resolved() {
            Self::French => 1,
            Self::Spanish => 2,
            _ => 0,
        };
        let j = STRINGS.binary_search_by_key(&key, |x| x.0).ok()?;
        let labels = &STRINGS[j].1;
        Some(if labels[i].is_empty() {
            labels[0]
        } else {
            labels[i]
        })
    }
    pub fn text(self, key: &'static str) -> &'static str {
        self.lookup(key).unwrap_or(key)
    }
}
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}
impl Theme {
    pub fn from_code(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }
    pub fn code(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }
    pub fn dark(self) -> bool {
        unsafe {
            let mut contrast = HIGHCONTRASTW {
                cbSize: size_of::<HIGHCONTRASTW>() as _,
                ..Default::default()
            };
            if SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                (&raw mut contrast).cast(),
                0,
            ) != 0
                && contrast.dwFlags & 1 != 0
            {
                return false;
            }
            if self != Self::System {
                return self == Self::Dark;
            }
            let mut light = 1u32;
            let mut len = 4;
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                w!("AppsUseLightTheme"),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&raw mut light).cast(),
                &mut len,
            );
            light == 0
        }
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct Preferences {
    pub language: Language,
    pub theme: Theme,
}
impl Preferences {
    pub fn load(root: &Path) -> Self {
        let theme =
            Theme::from_code(&fs::read_to_string(root.join("theme.txt")).unwrap_or_default());
        let saved = read_json::<serde_json::Value>(root.join("language.json")).unwrap_or_default();
        let language = Language::from_code(saved["Language"].as_str().unwrap_or(""));
        Self { theme, language }
    }
    pub fn save_language(self, root: &Path) -> io::Result<()> {
        write_file(
            root.join("language.json"),
            serde_json::json!({"Language":self.language.code()})
                .to_string()
                .as_bytes(),
        )
    }
    pub fn save_theme(self, root: &Path) -> io::Result<()> {
        write_file(root.join("theme.txt"), self.theme.code().as_bytes())
    }
}
pub fn read_json<T: serde::de::DeserializeOwned>(path: PathBuf) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}
pub fn write_file(path: PathBuf, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?
    }
    let mut file = fs::File::create_new(&tmp)?;
    let result = file.write_all(bytes);
    drop(file);
    let result = result.and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
}
impl Placement {
    pub fn load(root: &Path) -> Self {
        let saved = read_json::<Self>(root.join("window-placement.json"))
            .filter(|p| p.width > 0 && p.height > 0);
        let mut p = saved.unwrap_or(Self {
            x: 0,
            y: 0,
            width: 1280,
            height: 860,
            maximized: false,
        });
        unsafe {
            let rect = RECT {
                left: p.x,
                top: p.y,
                right: p.x.saturating_add(p.width),
                bottom: p.y.saturating_add(p.height),
            };
            let mon = MonitorFromRect(&rect, MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as _,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut info) != 0 {
                let work = info.rcWork;
                p.width = p.width.min(work.right - work.left);
                p.height = p.height.min(work.bottom - work.top);
                if saved.is_none()
                    || rect.right <= work.left
                    || rect.bottom <= work.top
                    || rect.left >= work.right
                    || rect.top >= work.bottom
                {
                    p.x = work.left + (work.right - work.left - p.width) / 2;
                    p.y = work.top + (work.bottom - work.top - p.height) / 2;
                }
                p.x = p.x.clamp(work.left, work.right - p.width);
                p.y = p.y.clamp(work.top, work.bottom - p.height);
            }
        }
        p
    }
    pub fn save(self, root: &Path) -> io::Result<()> {
        write_file(
            root.join("window-placement.json"),
            &serde_json::to_vec(&self)?,
        )
    }
}
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ViewerPreferences {
    pub control: bool,
    pub clipboard: bool,
    pub relay_economy: bool,
}
impl Default for ViewerPreferences {
    fn default() -> Self {
        Self {
            control: true,
            clipboard: true,
            relay_economy: true,
        }
    }
}
impl ViewerPreferences {
    fn path(root: &Path, fingerprint: &str) -> PathBuf {
        use sha2::{Digest, Sha256};
        let key = Sha256::digest(fingerprint.to_ascii_uppercase().as_bytes());
        root.join("viewer-preferences")
            .join(format!("{key:X}.json"))
    }
    pub fn load(root: &Path, fingerprint: &str) -> Self {
        read_json(Self::path(root, fingerprint)).unwrap_or_default()
    }
    pub fn save(&self, root: &Path, fingerprint: &str) -> io::Result<()> {
        if fingerprint.is_empty() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        write_file(Self::path(root, fingerprint), &serde_json::to_vec(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_round_trip() {
        let path = std::env::temp_dir().join(format!("rd-prefs-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let settings = Preferences {
            theme: Theme::Dark,
            language: Language::French,
        };
        settings.save_theme(&path).unwrap();
        settings.save_language(&path).unwrap();
        let read = Preferences::load(&path);
        assert_eq!(read.language, Language::French);
        assert_eq!(read.theme, Theme::Dark);
        assert_eq!(read.language.text("Connection"), "Connexion");
        assert_eq!(Language::English.text("ConnectionComputers"), "Devices");
        assert!(STRINGS.len() > 400);
        for name in ["theme.txt", "language.json"] {
            fs::remove_file(path.join(name)).unwrap();
        }
        fs::remove_dir(path).unwrap();
    }
}
