#![windows_subsystem = "windows"]

#[path = "../../desktop/src/host_image.rs"]
mod host_image;
use rd_local_api::trial;
use std::io::{self, Read};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::{Child, Command};
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::*,
    Globalization::GetUserDefaultUILanguage,
    System::{LibraryLoader::GetModuleHandleW, Threading::*},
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

fn workspace_or_share_active(desktop: &[u16], active_share: &[u16]) -> bool {
    // A receiver can show its active-session notice without opening a workspace.
    [desktop, active_share].into_iter().any(|mutex| unsafe {
        let owner = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, mutex.as_ptr());
        if owner.is_null() {
            return false;
        }
        CloseHandle(owner);
        true
    })
}

fn launch() -> io::Result<Child> {
    let exe = std::env::current_exe()?.with_file_name("RemoteDebugger.exe");
    let dir = exe.parent().ok_or(io::ErrorKind::NotFound)?;
    let Some(pin) = option_env!("RD_DESKTOP_SHA256") else {
        return Command::new(&exe).current_dir(dir).spawn();
    };
    if dir != rd_local_api::product()? {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // A successful spawn owns the request. Only a failure before process
    // creation can use the embedded workspace in the signed product host.
    let desktop = || -> io::Result<Child> {
        if !trial::ready_for_trial() || trial::setup_pending(&rd_local_api::user_root()?, dir) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let path = dir.join("RemoteDebugger.Desktop.exe");
        let file = rd_update_job::pin_file(&path)?;
        if rd_update_job::digest(&file)? != pin {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Command::new(&path).current_dir(dir).spawn()
    };
    desktop().or_else(|_| {
        let host = host_image::Installed::open()?;
        Command::new(&host.path).current_dir(dir).spawn()
    })
}

fn open_ui() -> Option<Child> {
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
    if let Ok(root) = rd_local_api::user_root()
        && let Ok(file) = std::fs::File::open(root.join("language.json"))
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
        // During a session the workspace or receiver notice owns End support.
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
            let visible = child.is_none() && !workspace_or_share_active(mutex, &active_share);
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
    let mutex = wide(&rd_local_api::desktop_mutex()?);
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
    fn visibility_tracks_the_workspace_and_active_share_mutexes() {
        // The visibility probe releases each handle so the marker disappears on exit.
        let name = wide(&format!(
            r"Local\RemoteDebugger.TrayTest.{}",
            std::process::id()
        ));
        let share = wide(&format!(
            r"Local\RemoteDebugger.ShareTest.{}",
            std::process::id()
        ));
        assert!(!workspace_or_share_active(&name, &share));
        unsafe {
            let notice = CreateMutexW(null(), 0, share.as_ptr());
            assert!(!notice.is_null());
            assert!(workspace_or_share_active(&name, &share));
            CloseHandle(notice);
            assert!(!workspace_or_share_active(&name, &share));
            let handle = CreateMutexW(null(), 0, name.as_ptr());
            assert!(!handle.is_null());
            assert!(workspace_or_share_active(&name, &share));
            // A private, pre-signalled exit event exercises window and icon creation.
            // Our fixture owns the desktop mutex, so no taskbar icon can be published.
            let event = CreateEventW(null(), 0, 1, null());
            assert!(!event.is_null());
            tray(OwnedHandle::from_raw_handle(event), &name, None).unwrap();
            CloseHandle(handle);
        }
        assert!(!workspace_or_share_active(&name, &share));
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
