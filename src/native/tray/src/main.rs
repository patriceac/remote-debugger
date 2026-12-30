#![windows_subsystem = "windows"]

use sha2::{Digest, Sha256};
use std::io::{self, Read};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::*,
    Globalization::GetUserDefaultUILanguage,
    Security::{Authorization::ConvertSidToStringSidW, *},
    System::{LibraryLoader::GetModuleHandleW, RemoteDesktop::ProcessIdToSessionId, Threading::*},
    UI::{Shell::*, WindowsAndMessaging::*},
};
use windows_sys::core::w;

const LABELS: [[&str; 3]; 3] = include!(concat!(env!("OUT_DIR"), "/labels.rs"));
const QUIT: *const u16 = w!("Local\\RemoteDebugger.NativeTray.Quit");
const ICON_NOTIFY: u32 = WM_APP + 1;
const OPEN_UI: u32 = WM_APP + 2;
const REFRESH: u32 = WM_APP + 3;
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn labels(saved: &[u8], system: u16) -> [&'static str; 3] {
    let preference = serde_json::from_slice::<serde_json::Value>(saved).unwrap_or_default();
    let language = match preference["Language"]
        .as_str()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("en") => 0x09,
        Some("fr") => 0x0c,
        Some("es") => 0x0a,
        _ => system & 0x03ff,
    };
    LABELS[match language {
        0x0c => 1,
        0x0a => 2,
        _ => 0,
    }]
}

// Match SingleInstance.IdentityFor without taking ownership of the UI mutex.
fn desktop_mutex(sid: &str, session: u32) -> String {
    let hash = Sha256::digest(format!("{sid}\n{session}\ndesktop"));
    format!("Local\\RemoteDebugger.Gui.{hash:X}")
}

fn current_desktop() -> io::Result<Vec<u16>> {
    #[repr(C)]
    struct User {
        user: TOKEN_USER,
        _sid: [u8; SECURITY_MAX_SID_SIZE as usize],
    }
    unsafe {
        let mut token = null_mut();
        let mut session = 0;
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut session) == 0
            || OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut elevation = TOKEN_ELEVATION::default();
        let mut size = 0;
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        // The tray must only launch the interactive, unelevated desktop application.
        if session == 0 || elevation.TokenIsElevated != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut user: User = std::mem::zeroed();
        let mut sid = null_mut();
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            (&raw mut user).cast(),
            size_of::<User>() as u32,
            &mut size,
        ) == 0
            || ConvertSidToStringSidW(user.user.User.Sid, &mut sid) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut len = 0;
        while *sid.add(len) != 0 {
            len += 1;
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(sid, len));
        LocalFree(sid.cast());
        Ok(wide(&desktop_mutex(&text, session)))
    }
}

fn managed_tray_present(desktop: &[u16], active_share: &[u16]) -> bool {
    // Alternate-login sharing uses a separate notice without a workspace mutex.
    [desktop, active_share].into_iter().any(|mutex| unsafe {
        let owner = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, mutex.as_ptr());
        if owner.is_null() {
            return false;
        }
        CloseHandle(owner);
        true
    })
}

// A failed or stopped standby belongs to the installer's repair-capable host.
// Check only on an explicit Open, never from the idle message pump.
fn standby_running() -> bool {
    use windows_sys::Win32::System::Services::*;
    unsafe {
        let manager = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return false;
        }
        let service = OpenServiceW(manager, w!("RemoteDebuggerStandby"), SERVICE_QUERY_STATUS);
        CloseServiceHandle(manager);
        if service.is_null() {
            return false;
        }
        let mut status = SERVICE_STATUS::default();
        let queried = QueryServiceStatus(service, &mut status);
        CloseServiceHandle(service);
        queried != 0 && status.dwCurrentState == SERVICE_RUNNING
    }
}

// Only the dogfood tray is built with a signed desktop digest. If the
// protected pair has changed or the trial was removed, use the standard app.
fn native_image(directory: &std::path::Path) -> Option<(PathBuf, std::fs::File)> {
    use std::os::windows::fs::OpenOptionsExt;
    let pin = option_env!("RD_DESKTOP_SHA256")?;
    if pin.len() != 64 || !standby_running() {
        return None;
    }
    // Pending setup must stay with the signed installer-aware host. The
    // desktop independently checks its session, role and pending state.
    let profile = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("RemoteDebugger");
    if [
        profile.join("admin.pending.rdadmin"),
        profile.join("internet.pending.rdrelay"),
        directory.join(r"Support\pending-update.json"),
        directory.join(r"Updater\applying.json"),
    ]
    .iter()
    .any(|path| path.try_exists().unwrap_or(true))
    {
        return None;
    }
    let path = directory.join("RemoteDebugger.Desktop.exe");
    let file = std::fs::File::options()
        .read(true)
        .share_mode(1)
        .open(&path)
        .ok()?;
    let mut sha = Sha256::new();
    io::copy(&mut &file, &mut sha).ok()?;
    (format!("{:X}", sha.finalize()) == pin).then_some((path, file))
}

fn open_ui() -> Option<Child> {
    let launch = || {
        let exe = std::env::current_exe()?.with_file_name("RemoteDebugger.exe");
        let dir = exe.parent().ok_or(io::ErrorKind::NotFound)?;
        let trial = native_image(dir);
        let target = trial.as_ref().map(|(p, _)| p).unwrap_or(&exe);
        Command::new(target).current_dir(dir).spawn()
    };
    match launch() {
        Ok(child) => Some(child),
        Err(e) => {
            unsafe {
                MessageBoxW(
                    null_mut(),
                    wide(&e.to_string()).as_ptr(),
                    w!("Remote Debugger"),
                    MB_ICONERROR,
                );
            }
            None
        }
    }
}

fn menu(hwnd: HWND, coords: WPARAM) -> i32 {
    let mut language = Vec::new();
    if let Some(root) = std::env::var_os("LOCALAPPDATA")
        && let Ok(file) =
            std::fs::File::open(PathBuf::from(root).join("RemoteDebugger/language.json"))
    {
        let _ = file.take(1024).read_to_end(&mut language);
    }
    unsafe {
        let [open, end, quit] = labels(&language, GetUserDefaultUILanguage());
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return 0;
        }
        AppendMenuW(menu, MF_STRING, 1, wide(open).as_ptr());
        // During a session the managed tray owns its live End support action.
        AppendMenuW(menu, MF_STRING | MF_GRAYED, 2, wide(end).as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, 3, wide(quit).as_ptr());
        SetForegroundWindow(hwnd);
        let mut point = POINT {
            x: coords as i16 as i32,
            y: (coords >> 16) as i16 as i32,
        };
        if coords as u32 == u32::MAX {
            GetCursorPos(&mut point);
        }
        let result = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD,
            point.x,
            point.y,
            0,
            hwnd,
            null(),
        );
        DestroyMenu(menu);
        PostMessageW(hwnd, WM_NULL, 0, 0);
        result
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == ICON_NOTIFY {
            let action = match lp as u32 & 0xffff {
                WM_LBUTTONDBLCLK | NIN_KEYSELECT => 1,
                WM_CONTEXTMENU => menu(hwnd, wp),
                _ => 0,
            };
            match action {
                1 => {
                    PostMessageW(hwnd, OPEN_UI, 0, 0);
                }
                3 => PostQuitMessage(0),
                _ => {}
            }
        } else if msg == WM_DESTROY || (msg == WM_ENDSESSION && wp != 0) {
            PostQuitMessage(0);
        } else if msg >= 0xc000 && msg == GetWindowLongPtrW(hwnd, GWLP_USERDATA) as u32 {
            // Explorer restarted. Re-add the icon only if the UI isn't running.
            PostMessageW(hwnd, REFRESH, 0, 0);
        } else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        0
    }
}

// Shell_NotifyIconW is synchronous. Explorer owns its copy of the icon
// after NIM_ADD, so no shell module needs to stay loaded between updates.
fn notify(command: u32, data: &NOTIFYICONDATAW) -> bool {
    use windows_sys::Win32::System::LibraryLoader::*;
    type Notify = unsafe extern "system" fn(u32, *const NOTIFYICONDATAW) -> i32;
    unsafe {
        let shell = LoadLibraryExW(w!("shell32.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if shell.is_null() {
            return false;
        }
        let ok = GetProcAddress(shell, c"Shell_NotifyIconW".as_ptr().cast()).is_some_and(|proc| {
            // The signature matches the Windows SDK's Shell_NotifyIconW.
            // Neither the entry point nor any shell-owned data escapes.
            let call: Notify = std::mem::transmute(proc);
            let accepted = call(command, data) != 0;
            if accepted && command == NIM_ADD {
                call(NIM_SETVERSION, data);
            }
            accepted
        });
        FreeLibrary(shell);
        ok
    }
}

fn tray(quit: OwnedHandle, mutex: &[u16], mut child: Option<Child>) -> io::Result<()> {
    unsafe {
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: w!("RemoteDebugger.NativeTray"),
            ..Default::default()
        };
        let icon = LoadImageW(
            instance,
            std::ptr::without_provenance(1), // MAKEINTRESOURCEW(1) from winresource
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_SHARED,
        );
        if icon.is_null() || RegisterClassW(&class) == 0 {
            return Err(io::Error::last_os_error());
        }
        let hwnd = CreateWindowExW(
            0,
            class.lpszClassName,
            w!("Remote Debugger"),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        SetWindowLongPtrW(
            hwnd,
            GWLP_USERDATA,
            RegisterWindowMessageW(w!("TaskbarCreated")) as isize,
        );
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            hIcon: icon,
            uCallbackMessage: ICON_NOTIFY,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
            ..Default::default()
        };
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let tip = wide("Remote Debugger");
        data.szTip[..tip.len()].copy_from_slice(&tip);
        let active_share = wide(r"Local\RemoteDebugger.NativeTray.ActiveShare");
        let mut shown = false;
        let result = 'pump: loop {
            let visible = child.is_none() && !managed_tray_present(mutex, &active_share);
            if visible && !shown {
                shown = notify(NIM_ADD, &data);
            } else if !visible && shown {
                notify(NIM_DELETE, &data);
                shown = false;
            }
            // Wake immediately on shutdown and when our child exits. A periodic
            // mutex check also handles launches made directly from the desktop.
            let mut handles = [quit.as_raw_handle(), null_mut()];
            let (count, timeout) = if let Some(ui) = child.as_ref() {
                handles[1] = ui.as_raw_handle();
                (2, INFINITE)
            } else {
                (1, 1000)
            };
            match MsgWaitForMultipleObjectsEx(
                count,
                handles.as_ptr(),
                timeout,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            ) {
                WAIT_OBJECT_0 => break Ok(()),
                WAIT_FAILED => break Err(io::Error::last_os_error()),
                1 if count == 2 => {
                    child = None;
                    continue;
                }
                _ => {}
            }
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                match msg.message {
                    WM_QUIT => break 'pump Ok(()),
                    REFRESH => shown = false,
                    OPEN_UI if shown && child.is_none() => child = open_ui(),
                    _ => {
                        DispatchMessageW(&msg);
                    }
                }
            }
        };
        if shown {
            notify(NIM_DELETE, &data);
        }
        DestroyWindow(hwnd);
        result
    }
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let open = match args.as_slice() {
        [] => true,
        [arg] if arg == "--startup" => false,
        [arg] if arg == "--quit" => unsafe {
            let event = OpenEventW(EVENT_MODIFY_STATE, 0, QUIT);
            if event.is_null() {
                if GetLastError() == ERROR_FILE_NOT_FOUND {
                    return Ok(());
                }
                return Err(io::Error::last_os_error());
            }
            let event = OwnedHandle::from_raw_handle(event);
            if SetEvent(event.as_raw_handle()) == 0 {
                return Err(io::Error::last_os_error());
            }
            return Ok(());
        },
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    let mutex = current_desktop()?;
    let (quit, existing) = unsafe {
        let event = CreateEventW(null(), 0, 0, QUIT);
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        (
            OwnedHandle::from_raw_handle(event),
            GetLastError() == ERROR_ALREADY_EXISTS,
        )
    };
    let child = if open { open_ui() } else { None };
    if existing {
        return Ok(());
    }
    tray(quit, &mutex, child)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_managed_single_instance_scope() {
        assert_eq!(
            desktop_mutex("S-1-5-21-555", 42),
            r"Local\RemoteDebugger.Gui.3DC70C1D964CF2D58603B812CBE2459B295DE72B58FF12AB59DBCF02DF6FADB2"
        );
        // The visibility probe must not pin the managed mutex across UI exit.
        let name = wide(&format!(
            r"Local\RemoteDebugger.TrayTest.{}",
            std::process::id()
        ));
        let share = wide(&format!(
            r"Local\RemoteDebugger.ShareTest.{}",
            std::process::id()
        ));
        assert!(!managed_tray_present(&name, &share));
        unsafe {
            let notice = CreateMutexW(null(), 0, share.as_ptr());
            assert!(!notice.is_null());
            assert!(managed_tray_present(&name, &share));
            CloseHandle(notice);
            assert!(!managed_tray_present(&name, &share));
            let handle = CreateMutexW(null(), 0, name.as_ptr());
            assert!(!handle.is_null());
            assert!(managed_tray_present(&name, &share));
            // A private, pre-signalled exit event exercises window and icon creation.
            // Our fixture owns the desktop mutex, so no taskbar icon can be published.
            let event = CreateEventW(null(), 0, 1, null());
            assert!(!event.is_null());
            tray(OwnedHandle::from_raw_handle(event), &name, None).unwrap();
            CloseHandle(handle);
        }
        assert!(!managed_tray_present(&name, &share));
    }

    #[test]
    fn follows_desktop_language() {
        assert_eq!(
            labels(br#"{"Language":"es"}"#, 0x040c),
            ["Abrir", "Finalizar asistencia", "Salir"]
        );
        assert_eq!(labels(b"{}", 0x0c0c)[0], "Ouvrir");
        assert_eq!(labels(b"invalid", 0x0409)[2], "Quit");
    }
}
