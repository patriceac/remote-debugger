//! The remaining managed dialogs use the desktop's translation table and
//! on-disk preferences. Borrow requests and return UTF-8 only during the call.
use crate::identity::{Emit, bytes};
use rd_desktop::preferences::{Language, Preferences, Theme};
use serde::Deserialize;
use std::{io, path::PathBuf};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum Query {
    Text {
        key: String,
        value: String,
    },
    Culture {
        value: String,
    },
    Language {
        root: PathBuf,
    },
    SaveLanguage {
        root: PathBuf,
        value: Option<String>,
    },
    Theme {
        root: PathBuf,
    },
    SaveTheme {
        root: PathBuf,
        value: String,
    },
    NormalizeTheme {
        value: String,
    },
    Dark {
        value: String,
    },
}

fn culture(name: &str) -> Language {
    match Language::from_code(name) {
        Language::System => Language::English,
        language => language,
    }
}

fn lookup(query: Query) -> io::Result<&'static str> {
    Ok(match query {
        Query::Text { key, value } => culture(&value)
            .lookup(&key)
            .ok_or(io::ErrorKind::NotFound)?,
        Query::Culture { value } => culture(&value).code().unwrap_or("en"),
        Query::Language { root } => Preferences::load(&root).language.code().unwrap_or_default(),
        Query::SaveLanguage { root, value } => {
            Preferences {
                language: Language::from_code(value.as_deref().unwrap_or_default()),
                ..Default::default()
            }
            .save_language(&root)?;
            ""
        }
        Query::Theme { root } => Preferences::load(&root).theme.code(),
        Query::SaveTheme { root, value } => {
            Preferences {
                theme: Theme::from_code(&value),
                ..Default::default()
            }
            .save_theme(&root)?;
            ""
        }
        Query::NormalizeTheme { value } => Theme::from_code(&value).code(),
        Query::Dark { value } => {
            if Theme::from_code(&value).dark() {
                "1"
            } else {
                "0"
            }
        }
    })
}

/// # Safety
/// The input and result callback are valid only until the function returns.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_host_preferences(
    input: *const u8,
    len: usize,
    emit: Option<Emit>,
) -> i32 {
    let Some(emit) = emit else { return 0 };
    if len > 512 * 1024 {
        return 0;
    }
    let Some(query) =
        unsafe { bytes(input, len) }.and_then(|b| serde_json::from_slice::<Query>(b).ok())
    else {
        return 0;
    };
    let text = matches!(query, Query::Text { .. });
    match lookup(query) {
        Ok(value) => emit(value.as_ptr(), value.len()),
        Err(_) if text => -1,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => -2,
        Err(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn host_and_desktop_share_preferences_and_translations() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let host = |q| lookup(serde_json::from_value(q)?);
        host(json!({"op":"saveTheme","root":root,"value":" DARK "}))?;
        host(json!({"op":"saveLanguage","root":root,"value":"fr"}))?;
        let user = Preferences::load(root);
        assert_eq!(user.language, Language::French);
        assert_eq!(user.theme, Theme::Dark);
        assert_eq!(
            host(json!({"op":"text","key":"Connection","value":"fr-CA"}))?,
            user.language.text("Connection")
        );
        assert_eq!(host(json!({"op":"culture","value":"es-MX"}))?, "es");
        assert_eq!(host(json!({"op":"culture","value":"de-DE"}))?, "en");
        assert!(host(json!({"op":"text","key":"__no_such_string","value":"es"})).is_err());
        host(json!({"op":"saveLanguage","root":root,"value":null}))?;
        assert_eq!(host(json!({"op":"language","root":root}))?, "");
        assert_eq!(host(json!({"op":"theme","root":root}))?, "dark");
        Ok(())
    }
}
