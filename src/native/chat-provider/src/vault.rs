//! Same CurrentUser DPAPI payload and profile names used by the desktop client.
//! Only account labels and sign-in state leave this library.
use crate::{Accounts, Error, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    ptr,
};
use windows_sys::Win32::{
    Foundation::LocalFree, Security::Cryptography::*, Storage::FileSystem::*,
};
use zeroize::{Zeroize, Zeroizing};

const MAX_FILE: u64 = 4 * 1024 * 1024;
const FILE: &str = "accounts.dpapi";

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Profile {
    pub client_id: String,
    pub subject: String,
    pub email: String,
    #[serde(default)]
    pub id_token: String,
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub expires: i64,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub reconsent: bool,
}
impl Drop for Profile {
    fn drop(&mut self) {
        self.id_token.zeroize();
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}
impl Profile {
    pub fn allowed(&self) -> bool {
        ["resource.invoke", "chatgpt.tokens.use.direct"]
            .iter()
            .all(|required| {
                self.scope
                    .split_ascii_whitespace()
                    .any(|token| token == *required)
            })
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Store {
    pub host: String,
    selected: i32,
    pub profiles: Vec<Profile>,
}

impl Store {
    pub fn active(&self) -> Option<&Profile> {
        self.profiles.get(usize::try_from(self.selected).ok()?)
    }
    pub fn accounts(&self) -> Accounts {
        let current = self.active();
        Accounts {
            selected: usize::try_from(self.selected).ok(),
            signed_in: current.is_some_and(|p| {
                p.allowed() && !p.id_token.is_empty() && !p.access_token.is_empty()
            }),
            can_sign_out: current.is_some_and(|p| !p.id_token.is_empty()),
            labels: self
                .profiles
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    if self.profiles.len() == 1 {
                        p.email.clone()
                    } else {
                        format!("{} · {}", p.email, i + 1)
                    }
                })
                .collect(),
        }
    }
    pub fn replace(&mut self, root: &Path, profile: Profile) -> Result<()> {
        let allowed = profile.allowed();
        let mut next = self.clone();
        let index = next
            .profiles
            .iter()
            .position(|p| p.client_id == profile.client_id)
            .unwrap_or(next.profiles.len());
        if index == next.profiles.len() {
            next.profiles.push(profile);
        } else if next.profiles[index].subject != profile.subject {
            return Err(Error::SignIn);
        } else {
            next.profiles[index] = profile;
        }
        next.selected = index as i32;
        next.save(root)?;
        *self = next;
        if allowed {
            Ok(())
        } else {
            Err(Error::Restricted)
        }
    }
    pub fn clear_active(&mut self, root: &Path, reconsent: bool) -> Result<()> {
        let mut next = self.clone();
        let p = next
            .profiles
            .get_mut(self.selected as usize)
            .ok_or(Error::SignIn)?;
        p.id_token.zeroize();
        p.access_token.zeroize();
        p.refresh_token.zeroize();
        p.expires = 0;
        p.scope.clear();
        p.reconsent = reconsent;
        next.save(root)?;
        *self = next;
        Ok(())
    }
    pub fn save(&self, root: &Path) -> Result<()> {
        let dir = root.join("ChatGPT");
        if let Err(e) = fs::create_dir(&dir)
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e.into());
        }
        let _dir = directory(&dir)?;
        let mut bytes = Zeroizing::new(serde_json::to_vec(self)?);
        let protected = protect(&mut bytes, true)?;
        let temp = dir.join(format!("{}.tmp", uuid::Uuid::new_v4()));
        let mut file = File::options()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&temp)?;
        let written = file.write_all(&protected).and_then(|_| file.sync_all());
        drop(file);
        if let Err(e) = written.and_then(|_| fs::rename(&temp, dir.join(FILE))) {
            let _ = fs::remove_file(temp);
            return Err(e.into());
        }
        Ok(())
    }
}

fn directory(dir: &Path) -> io::Result<File> {
    let folder = File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir)?;
    let info = folder.metadata()?;
    if !info.is_dir() || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(folder)
}

pub(super) fn load(root: &Path) -> Result<Store> {
    if !root.is_absolute() {
        return Err(Error::Unavailable);
    }
    let dir = root.join("ChatGPT");
    let empty = || {
        Ok(Store {
            host: String::new(),
            selected: -1,
            profiles: vec![],
        })
    };
    let _folder = match directory(&dir) {
        Ok(folder) => folder,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return empty(),
        Err(e) => return Err(e.into()),
    };
    let file = match File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir.join(FILE))
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return empty(),
        Err(e) => return Err(e.into()),
    };
    let info = file.metadata()?;
    if !info.is_file()
        || info.len() > MAX_FILE
        || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(Error::Unavailable);
    }
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(MAX_FILE + 1).read_to_end(&mut bytes)?;
    let decoded = protect(&mut bytes, false)?;
    let store: Store = serde_json::from_slice(&decoded)?;
    if !store
        .host
        .strip_prefix("urn:uuid:")
        .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok())
        || store.selected < -1
        || store.selected >= store.profiles.len() as i32
        || store
            .profiles
            .iter()
            .any(|p| p.client_id.trim().is_empty() || p.subject.trim().is_empty())
    {
        return Err(Error::Unavailable);
    }
    Ok(store)
}

fn protect(bytes: &mut [u8], encrypt: bool) -> Result<Zeroizing<Vec<u8>>> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_FILE {
        return Err(Error::Unavailable);
    }
    let source = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_mut_ptr(),
    };
    let mut target = CRYPT_INTEGER_BLOB::default();
    // SAFETY: DPAPI borrows the input only during the call. The output is a
    // LocalAlloc buffer, erased here before being returned to Windows.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(
                &source,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut target,
            )
        } else {
            CryptUnprotectData(
                &source,
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut target,
            )
        };
        if ok == 0 || target.pbData.is_null() {
            return Err(Error::Unavailable);
        }
        let plain = std::slice::from_raw_parts_mut(target.pbData, target.cbData as usize);
        let result = if !plain.is_empty() && plain.len() as u64 <= MAX_FILE {
            Ok(Zeroizing::new(plain.to_vec()))
        } else {
            Err(Error::Unavailable)
        };
        plain.zeroize();
        LocalFree(target.pbData.cast());
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn isolated_fixture_preserves_registration_and_protects_the_rotating_grant() -> Result<()> {
        let root =
            std::env::current_exe()?.with_file_name(format!("synthetic-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let mut store = load(&root)?;
        store.host = format!("urn:uuid:{}", uuid::Uuid::new_v4());
        let profile: Profile = serde_json::from_value(
            serde_json::json!({"subject":"fixture","clientId":"local-test",
            "email":"fixture@example.invalid","idToken":"synthetic-id","accessToken":"synthetic-access-secret",
            "refreshToken":"synthetic-refresh","scope":"openid resource.invoke chatgpt.tokens.use.direct"}),
        )?;
        store.replace(&root, profile)?;
        let path = root.join("ChatGPT").join(FILE);
        assert!(!String::from_utf8_lossy(&fs::read(&path)?).contains("synthetic-access-secret"));
        let mut saved = load(&root)?;
        assert!(saved.accounts().signed_in);
        let mut different = saved.active().unwrap().clone();
        different.subject = "another".into();
        assert_eq!(saved.replace(&root, different), Err(Error::SignIn));
        saved.clear_active(&root, true)?;
        let reopened = load(&root)?;
        assert_eq!(reopened.accounts().labels, ["fixture@example.invalid"]);
        assert!(!reopened.accounts().signed_in);
        assert!(reopened.active().unwrap().refresh_token.is_empty());
        assert!(reopened.active().unwrap().reconsent);
        fs::remove_file(path)?;
        fs::remove_dir(root.join("ChatGPT"))?;
        fs::remove_dir(root)?;
        Ok(())
    }
}
