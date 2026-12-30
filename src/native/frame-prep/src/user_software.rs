//! Fixed, standard-user software worker. Only signed ticket and package data
//! select the release. The service never receives an installer or a cache path.
mod feed;
mod session;

use crate::user_package;
use feed::Feed;
use rd_update_job::{
    catalog::Entry,
    durable,
    mailbox::{
        self,
        SoftwareExit::{self, *},
        Ticket,
    },
    pin_file,
    user_package::UserPackage,
};
use std::{
    ffi::OsString,
    fs,
    io::{self, Write},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    ptr, slice, str,
};
use time::OffsetDateTime;
use windows_sys::{
    Win32::{
        Globalization::{CSTR_EQUAL, CompareStringOrdinal},
        System::{Com::CoTaskMemFree, Threading::CREATE_NO_WINDOW},
        UI::Shell::{FOLDERID_LocalAppData, FOLDERID_ProgramFiles, SHGetKnownFolderPath},
    },
    core::GUID,
};

type Outcome<T> = Result<T, SoftwareExit>;
type Eligible = unsafe extern "system" fn(*const Ticket) -> i32;
// InstallerProfile verifies platform-specific formats. A null eligibility
// callback means verify only. All arguments are borrowed for this call.
type Profile =
    extern "system" fn(*const u8, i32, *const u16, Option<Eligible>, *const Ticket) -> i32;

fn storage(e: io::Error) -> SoftwareExit {
    match e.kind() {
        io::ErrorKind::InvalidData
        | io::ErrorKind::InvalidInput
        | io::ErrorKind::PermissionDenied => InvalidPackage,
        _ => StorageFailure,
    }
}

fn download(e: io::Error) -> SoftwareExit {
    if e.kind() == io::ErrorKind::InvalidData {
        InvalidPackage
    } else {
        Retry
    }
}

fn folder(id: &GUID) -> Outcome<PathBuf> {
    let mut raw = ptr::null_mut();
    unsafe {
        let status = SHGetKnownFolderPath(id, 0, ptr::null_mut(), &mut raw);
        if raw.is_null() || status < 0 {
            CoTaskMemFree(raw.cast());
            return Err(StorageFailure);
        }
        let mut len = 0;
        while *raw.add(len) != 0 {
            len += 1;
        }
        let path = PathBuf::from(OsString::from_wide(slice::from_raw_parts(raw, len)));
        CoTaskMemFree(raw.cast());
        if !path.is_absolute() {
            return Err(InvalidPackage);
        }
        Ok(path)
    }
}

fn ticket(id: &str) -> Outcome<Ticket> {
    let product = folder(&FOLDERID_ProgramFiles)?.join("RemoteDebugger");
    let file = std::env::current_exe().map_err(storage)?;
    let actual: Vec<_> = file.as_os_str().encode_wide().collect();
    let expected: Vec<_> = product
        .join("RemoteDebugger.exe")
        .as_os_str()
        .encode_wide()
        .collect();
    if unsafe {
        CompareStringOrdinal(
            actual.as_ptr(),
            actual.len() as i32,
            expected.as_ptr(),
            expected.len() as i32,
            1,
        )
    } != CSTR_EQUAL
    {
        return Err(InvalidPackage);
    }
    mailbox::read::<Ticket>(&product.join(r"Updater\software-ticket.json"))
        .map_err(storage)?
        .filter(|t| t.order.id == id)
        .ok_or(InvalidPackage)
}

fn authorize(ticket: &Ticket, sid: &str) -> Outcome<()> {
    let now = OffsetDateTime::now_utc();
    let target = &ticket.order.target;
    if !ticket.matches_session(target, sid, now) {
        return Err(InvalidPackage);
    }
    ticket.order.verify(target, now).map_err(|_| InvalidPackage)
}

fn eligible(ticket: &Ticket) -> Outcome<()> {
    if !session::current() {
        return Err(NoUser);
    }
    authorize(ticket, &session::standard_sid().ok_or(NoUser)?)
}

unsafe extern "system" fn recheck(ticket: *const Ticket) -> i32 {
    // The synchronous profile call keeps this exact verified ticket alive.
    match unsafe { ticket.as_ref() }
        .ok_or(InvalidPackage)
        .and_then(eligible)
    {
        Ok(()) => 1,
        Err(NoUser) => 0,
        Err(_) => -1,
    }
}

enum Package {
    Solitaire(UserPackage),
    Catalog(Entry),
}

impl Package {
    fn layout(&self) -> (usize, usize, &'static str) {
        const MIB: usize = 1024 * 1024;
        match self {
            Self::Solitaire(p) => (p.size as usize, 16 * MIB, "exe"),
            Self::Catalog(e) => (
                e.size as usize,
                MIB,
                match e.kind.as_str() {
                    "msi" => "msi",
                    "msix" => "msix",
                    _ => "exe",
                },
            ),
        }
    }

    fn apply(
        &self,
        file: &Path,
        root: &Path,
        locale: &str,
        profile: Profile,
        install: Option<&Ticket>,
    ) -> Outcome<SoftwareExit> {
        // Deny replacement or modification until the installer has exited.
        let _held = pin_file(file).map_err(storage)?;
        match self {
            Self::Solitaire(package) => {
                package.verify_installer(file).map_err(storage)?;
                let Some(ticket) = install else {
                    return Ok(Prepared);
                };
                let lang = user_package::setup_language(locale).map_err(storage)?;
                let mut cmd = setup(file, lang)?;
                eligible(ticket)?;
                if !cmd.status().map_err(|_| Failed)?.success() {
                    return Ok(Failed);
                }
                Ok(user_package::installed(package, root, true)
                    .map_err(storage)?
                    .unwrap_or(Failed))
            }
            Self::Catalog(entry) => {
                let json = serde_json::to_vec(entry).map_err(|_| InvalidPackage)?;
                let path: Vec<_> = file.as_os_str().encode_wide().chain([0]).collect();
                let result = profile(
                    json.as_ptr(),
                    json.len() as i32,
                    path.as_ptr(),
                    install.map(|_| recheck as Eligible),
                    install.map_or(ptr::null(), ptr::from_ref),
                );
                match result {
                    n if n == Prepared as i32 && install.is_none() => Ok(Prepared),
                    n if n == Installed as i32 && install.is_some() => Ok(Installed),
                    n if n == InUse as i32 && install.is_some() => Ok(InUse),
                    n if n == NoUser as i32 => Err(NoUser),
                    n if n == InvalidPackage as i32 => Err(InvalidPackage),
                    n if n == StorageFailure as i32 => Err(StorageFailure),
                    _ => Err(Failed),
                }
            }
        }
    }
}

fn setup(file: &Path, language: &str) -> Outcome<Command> {
    let mut cmd = Command::new(file);
    cmd.current_dir(file.parent().ok_or(InvalidPackage)?)
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            "/NOCLOSEAPPLICATIONS",
            "/NORESTARTAPPLICATIONS",
            "/SP-",
        ])
        .arg(format!("/LANG={language}"));
    Ok(cmd)
}

fn prepare(
    cache: &Path,
    size: usize,
    chunk: usize,
    mut get: impl FnMut(usize, usize) -> io::Result<Vec<u8>>,
    verify: impl FnOnce(&Path) -> Outcome<SoftwareExit>,
) -> Outcome<SoftwareExit> {
    let dir = cache.parent().ok_or(InvalidPackage)?;
    let ext = cache
        .extension()
        .and_then(|s| s.to_str())
        .ok_or(InvalidPackage)?;
    let partial = cache.with_extension(format!("part.{ext}"));
    durable::safe(cache).map_err(storage)?;
    fs::create_dir_all(dir).map_err(storage)?;
    let result = (|| {
        let mut file = durable::create(&partial).map_err(storage)?;
        for (i, start) in (0..size).step_by(chunk).enumerate() {
            let expected = chunk.min(size - start);
            let bytes = get(i, expected).map_err(download)?;
            if bytes.len() != expected {
                return Err(InvalidPackage);
            }
            file.write_all(&bytes).map_err(storage)?;
        }
        file.sync_all().map_err(storage)?;
        drop(file);
        let status = verify(&partial)?;
        if status != Prepared {
            return Err(status);
        }
        durable::replace(&partial, cache).map_err(storage)?;
        Ok(Prepared)
    })();
    if result.is_err() {
        durable::remove(&partial).map_err(storage)?;
    }
    result
}

fn run(id: &str, locale: &str, profile: Profile) -> Outcome<SoftwareExit> {
    let sid = session::standard_sid().ok_or(Elevated)?;
    if !session::current() {
        return Err(NoUser);
    }
    let ticket = ticket(id)?;
    authorize(&ticket, &sid)?;
    let _once = session::acquire().map_err(storage)?.ok_or(Retry)?;
    let order = &ticket.order;
    let feed = Feed::open(order).map_err(download)?;
    let bytes = feed.manifest().map_err(download)?;
    let package = if order.package_id == "solitaire-collection" {
        Package::Solitaire(UserPackage::parse(&bytes, Some(order)).map_err(|_| InvalidPackage)?)
    } else {
        Package::Catalog(Entry::parse(&bytes, order).map_err(|_| InvalidPackage)?)
    };
    let (size, chunk, ext) = package.layout();
    let local = folder(&FOLDERID_LocalAppData)?;
    let root = local.join(r"Programs\Solitaire Collection");
    let cache = local
        .join(r"RemoteDebugger\Software")
        .join(format!("{}.{ext}", order.sha256));
    durable::safe(&cache).map_err(storage)?;
    let inspect = ticket.phase == "inspect";
    if let Package::Solitaire(p) = &package
        && let Some(status) = user_package::installed(p, &root, inspect).map_err(storage)?
    {
        if inspect && status == LauncherPending {
            match eligible(&ticket) {
                Ok(()) => user_package::resume(p, &root).map_err(storage)?,
                Err(NoUser) => {}
                Err(e) => return Err(e),
            }
        }
        durable::remove(&cache).map_err(storage)?;
        return Ok(status);
    }
    match ticket.phase.as_str() {
        "prepare" => prepare(
            &cache,
            size,
            chunk,
            |i, n| feed.chunk(i, n),
            |path| package.apply(path, &root, locale, profile, None),
        ),
        "install" => {
            if !cache.try_exists().map_err(storage)? {
                return Err(Retry);
            }
            let result = package.apply(&cache, &root, locale, profile, Some(&ticket));
            if !matches!(result, Ok(InUse)) {
                durable::remove(&cache).map_err(storage)?;
            }
            result
        }
        _ => Err(Failed),
    }
}

/// # Safety
/// The host lends the UTF-8 job ID and UI locale for this synchronous call.
/// Profile must not retain the eligibility callback or ticket after returning.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_user_software(
    id: *const u8,
    len: usize,
    locale: *const u8,
    count: usize,
    profile: Option<Profile>,
) -> i32 {
    let Some(profile) = profile else {
        return Failed as i32;
    };
    if len != 32 || id.is_null() || count == 0 || count > 16 || locale.is_null() {
        return InvalidPackage as i32;
    }
    let id = unsafe { slice::from_raw_parts(id, len) };
    let locale = unsafe { slice::from_raw_parts(locale, count) };
    let (Ok(id), Ok(locale)) = (str::from_utf8(id), str::from_utf8(locale)) else {
        return InvalidPackage as i32;
    };
    run(id, locale, profile).unwrap_or_else(|exit| exit) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_complete_verified_download_replaces_the_cache() {
        let dir = std::env::temp_dir().join(format!("rd-worker-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let cache = dir.join("fixture.msi");
        let partial = dir.join("fixture.part.msi");
        fs::write(&cache, b"old").unwrap();
        let chunks = |i: usize, n: usize| Ok(vec![i as u8; n]);
        assert_eq!(
            prepare(&cache, 5, 3, |_, _| Ok(vec![0]), |_| unreachable!()),
            Err(InvalidPackage)
        );
        assert_eq!(
            prepare(
                &cache,
                5,
                3,
                |_, _| Err(io::ErrorKind::TimedOut.into()),
                |_| unreachable!()
            ),
            Err(Retry)
        );
        assert_eq!(
            prepare(&cache, 5, 3, chunks, |_| Err(InvalidPackage)),
            Err(InvalidPackage)
        );
        assert_eq!(fs::read(&cache).unwrap(), b"old");
        assert!(!partial.exists());
        assert_eq!(
            prepare(&cache, 5, 3, chunks, |file| {
                assert_eq!(file, partial);
                assert_eq!(fs::read(file).unwrap(), [0, 0, 0, 1, 1]);
                Ok(Prepared)
            }),
            Ok(Prepared)
        );
        assert_eq!(fs::read(&cache).unwrap(), [0, 0, 0, 1, 1]);
        assert!(!partial.exists());
        fs::remove_file(cache).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    #[ignore = "requires a locally staged signed Solitaire release"]
    fn prepare_local_release_without_launching_setup() {
        extern "system" fn no_catalog(
            _: *const u8,
            _: i32,
            _: *const u16,
            _: Option<Eligible>,
            _: *const Ticket,
        ) -> i32 {
            Failed as i32
        }
        let source = PathBuf::from(std::env::var_os("RD_TEST_SOFTWARE_DIR").unwrap());
        let manifest = fs::read(source.join("manifest.json")).unwrap();
        let release = UserPackage::parse(&manifest, None).unwrap();
        let dir = std::env::temp_dir().join(format!("rd-worker-signed-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let cache = dir.join("fixture.exe");
        let package = Package::Solitaire(release);
        let (size, chunk, _) = package.layout();
        let result = prepare(
            &cache,
            size,
            chunk,
            |i, _| fs::read(source.join(format!("{i}.bin"))),
            |path| package.apply(path, &dir, "en", no_catalog, None),
        );
        durable::remove(&cache).unwrap();
        fs::remove_dir(dir).unwrap();
        assert_eq!(result, Ok(Prepared));
    }

    #[test]
    fn setup_uses_only_fixed_no_restart_switches() {
        let file = Path::new(r"C:\Fixture path\setup.exe");
        let cmd = setup(file, "french").unwrap();
        assert_eq!(cmd.get_program(), file);
        assert_eq!(cmd.get_current_dir(), file.parent());
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            [
                "/VERYSILENT",
                "/SUPPRESSMSGBOXES",
                "/NORESTART",
                "/NOCLOSEAPPLICATIONS",
                "/NORESTARTAPPLICATIONS",
                "/SP-",
                "/LANG=french",
            ]
        );
    }
}
