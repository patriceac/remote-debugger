//! Both endpoints validate the peer's kernel-reported PID, Windows session,
//! token owner, elevation and exact image path before sending any command.
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    io,
    marker::PhantomData,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr::null_mut,
    rc::Rc,
};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::{
    Win32::{
        Foundation::*,
        Globalization::{CSTR_EQUAL, CompareStringOrdinal},
        Security::{Authorization::*, *},
        System::{
            Com::CoTaskMemFree, Pipes::*, RemoteDesktop::ProcessIdToSessionId, Threading::*,
            WindowsProgramming::GetComputerNameW,
        },
        UI::Shell::{
            FOLDERID_LocalAppData, FOLDERID_ProgramData, FOLDERID_ProgramFiles,
            SHGetKnownFolderPath,
        },
    },
    core::w,
};

fn checked(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: only called on the unique result of a Win32 creation/open call.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn same_path(left: &[u16], right: &[u16]) -> bool {
    // SAFETY: both slices have explicit lengths and contain native paths.
    unsafe {
        CompareStringOrdinal(
            left.as_ptr(),
            left.len() as i32,
            right.as_ptr(),
            right.len() as i32,
            1,
        ) == CSTR_EQUAL
    }
}

pub fn machine_name() -> io::Result<String> {
    let mut name = [0; 256];
    let mut len = name.len() as u32;
    // SAFETY: len identifies the capacity, then the actual result length.
    checked(unsafe { GetComputerNameW(name.as_mut_ptr(), &mut len) })?;
    Ok(String::from_utf16_lossy(&name[..len as usize]))
}

/// The workspace keeps its writing end open until sync exits. Require the
/// pipe server to be the OS-reported parent in this same Windows logon.
/// The caller separately holds both images of the committed release.
pub fn desktop_parent(parent: u32) -> io::Result<OwnedHandle> {
    let (process, owner) =
        Identity::current()?.verify_peer(&std::io::stdin(), Some(parent), None)?;
    installed_workspace(&owner, &product()?)?;
    Ok(process)
}

pub struct Identity {
    sid: String,
    pub session: u32,
    elevated: bool,
    image: Vec<u16>,
}

impl Identity {
    pub fn current() -> io::Result<Self> {
        // SAFETY: the current-process pseudo handle must not be closed.
        Self::capture(unsafe { GetCurrentProcess() }, std::process::id())
    }

    fn capture(process: HANDLE, pid: u32) -> io::Result<Self> {
        #[repr(C)]
        struct User {
            entry: TOKEN_USER,
            sid: [u8; SECURITY_MAX_SID_SIZE as usize],
        }
        // SAFETY: the process handle is held by the caller. All token and
        // path queries supply the corresponding layout and exact buffer size.
        unsafe {
            let mut session = 0;
            checked(ProcessIdToSessionId(pid, &mut session))?;
            if session == 0 || session == u32::MAX {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let mut token = null_mut();
            checked(OpenProcessToken(process, TOKEN_QUERY, &mut token))?;
            let token = owned(token)?;
            let mut returned = 0;
            let mut elevation = TOKEN_ELEVATION::default();
            checked(GetTokenInformation(
                token.as_raw_handle(),
                TokenElevation,
                (&raw mut elevation).cast(),
                size_of_val(&elevation) as u32,
                &mut returned,
            ))?;
            let mut user: User = std::mem::zeroed();
            checked(GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                (&raw mut user).cast(),
                size_of::<User>() as u32,
                &mut returned,
            ))?;
            let mut text = null_mut();
            checked(ConvertSidToStringSidW(user.entry.User.Sid, &mut text))?;
            let mut len = 0;
            while *text.add(len) != 0 {
                len += 1;
            }
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            let mut image = vec![0; 32_768];
            let mut count = image.len() as u32;
            checked(QueryFullProcessImageNameW(
                process,
                0,
                image.as_mut_ptr(),
                &mut count,
            ))?;
            image.truncate(count as usize);
            image.shrink_to_fit();
            Ok(Self {
                sid,
                session,
                elevated: elevation.TokenIsElevated != 0,
                image,
            })
        }
    }

    pub fn name(&self, loopback_root: Option<&Path>) -> io::Result<String> {
        let scope = match loopback_root {
            Some(root) if !root.as_os_str().is_empty() => {
                let path = std::path::absolute(root)?;
                let scope = path.to_str().ok_or(io::ErrorKind::InvalidInput)?;
                if path.parent().is_some() {
                    scope.trim_end_matches(['\\', '/'])
                } else {
                    scope
                }
                .to_uppercase()
            }
            Some(_) => return Err(io::ErrorKind::InvalidInput.into()),
            None => "desktop".into(),
        };
        let digest = Sha256::digest(format!("{}\n{}\n{scope}", self.sid, self.session));
        Ok(format!("RemoteDebugger.Gui.{digest:X}"))
    }

    pub fn verify(&self, pipe: &impl AsRawHandle, hello: Option<u32>) -> io::Result<OwnedHandle> {
        self.verify_peer(pipe, hello, Some(&self.image))
            .map(|(process, _)| process)
    }

    // Legacy workspace shortcuts can restore a panel across installation
    // paths. No command, arguments, or result may use this activation check.
    pub(super) fn panel_activation(
        &self,
        pipe: &impl AsRawHandle,
        hello: Option<u32>,
    ) -> io::Result<OwnedHandle> {
        self.verify_peer(pipe, hello, None)
            .map(|(process, _)| process)
    }

    // The standalone and in-process workspaces use the same Rust window
    // class. Avoid opening the standalone listener on every CLI invocation.
    pub(super) fn host_window(pid: u32) -> io::Result<bool> {
        let process = owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) })?;
        let owner = Self::capture(process.as_raw_handle(), pid)?;
        let path = product()?.join("RemoteDebugger.exe");
        Ok(same_path(
            &owner.image,
            &path.as_os_str().encode_wide().collect::<Vec<_>>(),
        ))
    }

    /// Probe only. Commands always go through verify() with the requesting
    /// process's own image. The original workspace must validate its own CLI.
    pub(super) fn panel_owner(&self, pipe: &impl AsRawHandle, pid: u32) -> io::Result<()> {
        if self.elevated
            || installed_desktop()?.file_name()
                != Some(std::ffi::OsStr::new("RemoteDebugger.Desktop.exe"))
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let panel = product()?.join("RemoteDebugger.exe");
        let path: Vec<u16> = panel.as_os_str().encode_wide().collect();
        self.verify_peer(pipe, Some(pid), Some(&path)).map(drop)
    }

    fn verify_peer(
        &self,
        pipe: &impl AsRawHandle,
        hello: Option<u32>,
        expected_image: Option<&[u16]>,
    ) -> io::Result<(OwnedHandle, Self)> {
        let mut pid = 0;
        let mut session = 0;
        // SAFETY: the connected pipe remains open through both kernel queries.
        unsafe {
            if hello.is_some() {
                checked(GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid))?;
                checked(GetNamedPipeServerSessionId(
                    pipe.as_raw_handle(),
                    &mut session,
                ))?;
            } else {
                checked(GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut pid))?;
                checked(GetNamedPipeClientSessionId(
                    pipe.as_raw_handle(),
                    &mut session,
                ))?;
            }
            if pid == 0
                || pid > i32::MAX as u32
                || hello.is_some_and(|id| id != pid)
                || self.session != session
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let process = owned(OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            ))?;
            let other = Self::capture(process.as_raw_handle(), pid)?;
            if self.sid != other.sid
                || self.session != other.session
                || self.elevated != other.elevated
                || expected_image.is_some_and(|image| !same_path(image, &other.image))
                || WaitForSingleObject(process.as_raw_handle(), 0) != WAIT_TIMEOUT
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Use the same Remote Debugger installation and Windows session as the desktop.",
                ));
            }
            Ok((process, other))
        }
    }

    fn private<T>(
        &self,
        open: impl FnOnce(*mut SECURITY_ATTRIBUTES) -> io::Result<T>,
    ) -> io::Result<T> {
        let sddl = wide(&format!("O:{}D:P(A;;GA;;;{})", self.sid, self.sid));
        // SAFETY: only the current token's system-generated SID is inserted.
        // The API copies the descriptor before returning its object handle.
        unsafe {
            let mut descriptor = null_mut();
            checked(ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            ))?;
            let mut attr = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            let result = open(&mut attr);
            LocalFree(descriptor);
            result
        }
    }

    pub fn server(&self, pipe: &str) -> io::Result<NamedPipeServer> {
        self.private(|attr| unsafe {
            ServerOptions::new()
                .first_pipe_instance(true)
                .max_instances(1)
                .reject_remote_clients(true)
                .in_buffer_size(8192)
                .out_buffer_size(8192)
                .create_with_security_attributes_raw(pipe, attr.cast())
        })
    }

    pub fn mutex(&self, name: &str) -> io::Result<Workspace> {
        let name = wide(&format!("Local\\{name}"));
        let handle = self.private(|attr| unsafe { owned(CreateMutexW(attr, 0, name.as_ptr())) })?;
        Ok(Workspace {
            handle,
            owned: false,
            thread: PhantomData,
        })
    }
}

/// Mutex ownership is bound to the calling thread, including release on Drop.
pub struct Workspace {
    handle: OwnedHandle,
    owned: bool,
    thread: PhantomData<Rc<()>>,
}

impl Workspace {
    pub fn acquire(&mut self) -> io::Result<bool> {
        if !self.owned {
            self.owned = match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 0) } {
                WAIT_OBJECT_0 | WAIT_ABANDONED => true,
                WAIT_TIMEOUT => false,
                _ => return Err(io::Error::last_os_error()),
            };
        }
        Ok(self.owned)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        if self.owned {
            unsafe {
                ReleaseMutex(self.handle.as_raw_handle());
            }
        }
    }
}

fn product_path(folder: &windows_sys::core::GUID) -> io::Result<PathBuf> {
    let mut text = null_mut();
    // SAFETY: use the real Windows known folder, never an inherited
    // environment variable. Release the shell's allocated path exactly once.
    unsafe {
        if SHGetKnownFolderPath(folder, 0, null_mut(), &mut text) < 0 || text.is_null() {
            return Err(io::ErrorKind::NotFound.into());
        }
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        let path = PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(text, len)));
        CoTaskMemFree(text.cast());
        Ok(path.join("RemoteDebugger"))
    }
}

pub fn product() -> io::Result<PathBuf> {
    product_path(&FOLDERID_ProgramFiles)
}

pub fn user_root() -> io::Result<PathBuf> {
    product_path(&FOLDERID_LocalAppData)
}

/// Program Files and ProgramData subdirectories used by the support broker.
/// File presence alone never establishes service identity or availability.
pub fn support_paths() -> io::Result<(PathBuf, PathBuf)> {
    Ok((
        product()?.join("Support"),
        product_path(&FOLDERID_ProgramData)?.join("Support"),
    ))
}

fn installed_desktop() -> io::Result<PathBuf> {
    installed_workspace(&Identity::current()?, &product()?)
}

fn installed_workspace(this: &Identity, folder: &Path) -> io::Result<PathBuf> {
    if this.elevated {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    for name in ["RemoteDebugger.exe", "RemoteDebugger.Desktop.exe"] {
        let path = folder.join(name);
        if same_path(
            &this.image,
            &path.as_os_str().encode_wide().collect::<Vec<_>>(),
        ) {
            return Ok(path);
        }
    }
    Err(io::ErrorKind::PermissionDenied.into())
}

/// The tray observes the existing UI mutex without opening or owning it.
pub fn desktop_mutex() -> io::Result<String> {
    let identity = Identity::current()?;
    if identity.elevated {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(format!("Local\\{}", identity.name(None)?))
}

pub fn tray_event() -> io::Result<OwnedHandle> {
    owned(unsafe {
        OpenEventW(
            SYNCHRONIZATION_SYNCHRONIZE,
            0,
            w!("Local\\RemoteDebugger.NativeTray.Quit"),
        )
    })
}

/// Cold local status is the only command allowed to wake an installed GUI.
/// The UI must not inherit the MCP client's stdin/stdout/stderr pipes.
pub fn wake_self() -> bool {
    let Ok(path) = installed_desktop() else {
        return false;
    };
    let Ok(_tray) = tray_event() else {
        return false;
    };
    Command::new(path)
        .args(["--machine-startup", "--local-request"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_uses_the_inherited_pipe_and_rejects_an_unrelated_pid() -> io::Result<()> {
        const PARENT: &str = "RD_TEST_SYNC_PARENT";
        if let Ok(value) = std::env::var(PARENT) {
            let pid = value.parse::<u32>().unwrap();
            let me = Identity::current()?;
            let input = std::io::stdin();
            assert!(me.verify(&input, Some(pid.wrapping_add(1))).is_err());
            let _held = me.verify(&input, Some(pid))?;
            // This test executable is not an installed workspace.
            assert!(desktop_parent(pid).is_err());
            return Ok(());
        }
        let mut child = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "identity::tests::sync_uses_the_inherited_pipe_and_rejects_an_unrelated_pid",
            ])
            .env(PARENT, std::process::id().to_string())
            .stdin(Stdio::piped())
            .spawn()?;
        let _channel = child.stdin.take();
        assert!(child.wait()?.success());
        Ok(())
    }

    #[test]
    fn support_sync_accepts_only_the_two_installed_standard_user_workspaces() {
        let folder = Path::new(r"C:\Program Files\RemoteDebugger");
        let mut owner = Identity {
            sid: "S-1-5-21-555".into(),
            session: 42,
            elevated: false,
            image: vec![],
        };
        for name in ["RemoteDebugger.exe", "RemoteDebugger.Desktop.exe"] {
            let path = folder.join(name);
            owner.image = path.as_os_str().encode_wide().collect();
            assert_eq!(installed_workspace(&owner, folder).unwrap(), path);
            owner.elevated = true;
            assert!(installed_workspace(&owner, folder).is_err());
            owner.elevated = false;
        }
        for path in [
            folder.join("RemoteDebugger.Tray.exe"),
            folder.join("RemoteDebugger.exe.old"),
            PathBuf::from(r"C:\Other\RemoteDebugger.Desktop.exe"),
            PathBuf::from(r"C:\Other\RemoteDebugger.exe"),
        ] {
            owner.image = path.as_os_str().encode_wide().collect();
            assert!(installed_workspace(&owner, folder).is_err());
        }
    }

    #[test]
    fn tray_and_windows_workspace_agree_on_the_user_and_session() {
        let mut identity = Identity {
            sid: "S-1-5-21-555".into(),
            session: 42,
            elevated: false,
            image: vec![],
        };
        assert_eq!(
            identity.name(None).unwrap(),
            "RemoteDebugger.Gui.3DC70C1D964CF2D58603B812CBE2459B295DE72B58FF12AB59DBCF02DF6FADB2"
        );
        let normal = identity.name(None).unwrap();
        let lab = identity.name(Some(Path::new(r"C:\lab\agent"))).unwrap();
        assert_ne!(lab, normal);
        assert_eq!(
            lab,
            identity.name(Some(Path::new(r"c:\LAB\agent\"))).unwrap()
        );
        assert_ne!(
            lab,
            identity
                .name(Some(Path::new(r"C:\lab\controller")))
                .unwrap()
        );
        identity.session += 1;
        assert_ne!(normal, identity.name(None).unwrap());
        identity.session -= 1;
        identity.sid.push('6');
        assert_ne!(normal, identity.name(None).unwrap());
    }
}
