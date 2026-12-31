//! The installed setup prompt keeps the passphrase in a masked Win32 edit.
//! Only the authenticated, DPAPI-protected recovery is returned to the host.
use crate::{
    identity::{Emit, bytes},
    protected_setup::activate,
};
use serde::Deserialize;
use std::{
    cell::Cell,
    ptr::{null, null_mut},
    sync::Arc,
    thread::JoinHandle,
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT, WPARAM},
        Graphics::{
            Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
            Gdi::*,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{EM_EMPTYUNDOBUFFER, EM_SETLIMITTEXT, SetWindowTheme},
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{EnableWindow, SetFocus},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};
use zeroize::Zeroizing;

const PASSWORD: i32 = 101;
const ERROR_LABEL: i32 = 102;
const MAX_CHARS: usize = 1024;

#[derive(Deserialize)]
struct Prompt {
    root: String,
    trusted: String,
    title: String,
    help: String,
    label: String,
    button: String,
    rejected: String,
    dark: bool,
}

struct Dialog {
    prompt: Arc<Prompt>,
    publish: Emit,
    worker: Cell<Option<JoinHandle<bool>>>,
    busy: Cell<bool>,
    verified: Cell<bool>,
    font: Cell<HFONT>,
    brush: HBRUSH,
    dpi: Cell<i32>,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn label(edit: HWND, name: &str) {
    use windows::Win32::{
        Foundation::HWND,
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        UI::Accessibility::{CAccPropServices, IAccPropServices, PROPID_ACC_NAME},
    };
    unsafe {
        if let Ok(props) =
            CoCreateInstance::<_, IAccPropServices>(&CAccPropServices, None, CLSCTX_INPROC_SERVER)
        {
            let _ = props.SetHwndPropStr(
                HWND(edit),
                OBJID_CLIENT as u32,
                CHILDID_SELF,
                PROPID_ACC_NAME,
                windows::core::PCWSTR(wide(name).as_ptr()),
            );
        }
    }
}

impl Dialog {
    fn px(&self, n: i32) -> i32 {
        (n * self.dpi.get() + 48) / 96
    }

    fn initialize(&self, hwnd: HWND) -> bool {
        let p = &self.prompt;
        let px = |n| self.px(n);
        unsafe {
            let dpi = GetDpiForWindow(hwnd) as i32;
            self.dpi.set(dpi);
            let font = CreateFontW(
                -(11 * dpi + 36) / 72,
                0,
                0,
                0,
                FW_NORMAL as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                CLEARTYPE_QUALITY as u32,
                0,
                w!("Segoe UI"),
            );
            self.font.set(font);
            let dc = GetDC(hwnd);
            if dc.is_null() || font.is_null() {
                if !dc.is_null() {
                    ReleaseDC(hwnd, dc);
                }
                return false;
            }
            let old = SelectObject(dc, font);
            let measure = |text: &str| {
                let mut area = RECT {
                    right: px(470),
                    ..Default::default()
                };
                DrawTextW(
                    dc,
                    wide(text).as_ptr(),
                    -1,
                    &mut area,
                    DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
                );
                area
            };
            let help = measure(&p.help).bottom;
            let button = (measure(&p.button).right + px(18)).max(px(150));
            let error = measure(&p.rejected).bottom;
            SelectObject(dc, old);
            ReleaseDC(hwnd, dc);

            let mut monitor = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(
                MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                &mut monitor,
            ) == 0
            {
                return false;
            }
            let area = monitor.rcWork;
            let (width, height) = (px(540), px(300));
            SetWindowPos(
                hwnd,
                null_mut(),
                (area.left + area.right - width) / 2,
                (area.top + area.bottom - height) / 2,
                width,
                height,
                SWP_NOZORDER,
            );
            SetWindowTextW(hwnd, wide(&p.title).as_ptr());
            if p.dark {
                let enabled: i32 = 1;
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                    (&raw const enabled).cast(),
                    4,
                );
            }
            let child = |class, id: i32, text: &str, style: u32, x, y, width, height| {
                let edit = id == PASSWORD;
                let control = CreateWindowExW(
                    if edit { WS_EX_CLIENTEDGE } else { 0 },
                    class,
                    wide(text).as_ptr(),
                    WS_CHILD | WS_VISIBLE | style,
                    x,
                    y,
                    width,
                    height,
                    hwnd,
                    id as _,
                    GetModuleHandleW(null()),
                    null(),
                );
                if !control.is_null() {
                    SendMessageW(control, WM_SETFONT, font as usize, 0);
                    if p.dark && (edit || id == IDOK) {
                        SetWindowTheme(control, w!("DarkMode_Explorer"), null());
                    }
                }
                control
            };
            // Same top-down margins, edit width and minimum button size as the original dialog.
            let explanation = child(w!("STATIC"), 103, &p.help, 0, px(24), px(24), px(470), help);
            let edit = child(
                w!("EDIT"),
                PASSWORD,
                "",
                WS_TABSTOP | (ES_PASSWORD | ES_AUTOHSCROLL) as u32,
                px(27),
                px(43) + help,
                px(470),
                px(27),
            );
            let ok = child(
                w!("BUTTON"),
                IDOK,
                &p.button,
                WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
                px(24),
                px(89) + help,
                button,
                px(38),
            );
            let state = child(
                w!("STATIC"),
                ERROR_LABEL,
                "",
                0,
                px(27),
                px(137) + help,
                px(470),
                error,
            );
            if [explanation, edit, ok, state].iter().any(|h| h.is_null()) {
                return false;
            }
            label(edit, &p.label);
            SendMessageW(edit, EM_SETLIMITTEXT, MAX_CHARS, 0);
            SendMessageW(hwnd, DM_SETDEFID, IDOK as usize, 0);
            SetFocus(edit);
            true
        }
    }

    fn submit(&self, hwnd: HWND) {
        if self.busy.replace(true) {
            return;
        }
        // Move only the allocation into the worker, never a stack copy of the input.
        let mut input = Zeroizing::new(vec![0u16; MAX_CHARS + 1]);
        let len = unsafe {
            EnableWindow(GetDlgItem(hwnd, IDOK), 0);
            let len = GetDlgItemTextW(hwnd, PASSWORD, input.as_mut_ptr(), input.len() as i32);
            SetDlgItemTextW(hwnd, PASSWORD, w!(""));
            SendDlgItemMessageW(hwnd, PASSWORD, EM_EMPTYUNDOBUFFER, 0, 0);
            len as usize
        };
        let prompt = self.prompt.clone();
        let publish = self.publish;
        if unsafe { SetTimer(hwnd, 1, 50, None) } != 0
            && let Ok(job) = std::thread::Builder::new().spawn(move || {
                let mut secret = Zeroizing::new(String::with_capacity(3 * len));
                for ch in char::decode_utf16(input[..len].iter().copied()) {
                    let Ok(ch) = ch else {
                        return false;
                    };
                    secret.push(ch);
                }
                drop(input);
                activate(
                    prompt.root.as_bytes(),
                    prompt.trusted.as_bytes(),
                    secret.as_bytes(),
                    publish,
                ) == Some(1)
            })
        {
            self.worker.set(Some(job));
        } else {
            self.finish(hwnd, false);
        }
    }

    fn finish(&self, hwnd: HWND, verified: bool) {
        unsafe {
            KillTimer(hwnd, 1);
            if verified {
                self.verified.set(true);
                EndDialog(hwnd, IDOK as isize);
            } else {
                SetDlgItemTextW(hwnd, ERROR_LABEL, wide(&self.prompt.rejected).as_ptr());
                self.busy.set(false);
                EnableWindow(GetDlgItem(hwnd, IDOK), 1);
                SetFocus(GetDlgItem(hwnd, PASSWORD));
            }
        }
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    // All window messages are dispatched on the calling thread. State can be
    // borrowed reentrantly as Windows creates controls and changes focus.
    unsafe {
        let slot = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if msg == WM_INITDIALOG && slot == 0 {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, l);
            if !(&*(l as *const Dialog)).initialize(hwnd) {
                EndDialog(hwnd, 0);
            }
            return 0;
        }
        let Some(d) = (slot as *const Dialog).as_ref() else {
            return 0;
        };
        match msg {
            WM_COMMAND if w as u16 == IDOK as u16 => d.submit(hwnd),
            WM_COMMAND | WM_CLOSE if msg == WM_CLOSE || w as u16 == IDCANCEL as u16 => {
                if !d.busy.get() {
                    EndDialog(hwnd, 0);
                }
            }
            WM_TIMER if w == 1 => {
                if let Some(job) = d.worker.take() {
                    if job.is_finished() {
                        d.finish(hwnd, job.join().unwrap_or(false));
                    } else {
                        d.worker.set(Some(job));
                    }
                }
            }
            WM_GETMINMAXINFO => {
                let min = &mut (*(l as *mut MINMAXINFO)).ptMinTrackSize;
                min.x = d.px(540);
                min.y = d.px(300);
            }
            WM_SETCURSOR if w as HWND == GetDlgItem(hwnd, IDOK) => {
                SetCursor(LoadCursorW(null_mut(), IDC_HAND));
            }
            WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT if d.prompt.dark => {
                SetTextColor(w as HDC, 0xf0f0f0);
                SetBkColor(w as HDC, 0x2b2b2b);
                return d.brush as isize;
            }
            _ => return 0,
        }
        1
    }
}

/// # Safety
/// The signed host lends the UTF-8 prompt metadata and its publication
/// callback until the modal loop and any outstanding worker have returned.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_admin_setup(input: *const u8, len: usize, publish: Emit) -> i32 {
    if len == 0 || len > 65536 {
        return 0;
    }
    let Some(prompt) =
        unsafe { bytes(input, len) }.and_then(|b| serde_json::from_slice::<Prompt>(b).ok())
    else {
        return 0;
    };
    // Empty dialog template. All translated controls are sized after the DPI is known.
    #[repr(C, align(4))]
    struct Template {
        header: DLGTEMPLATE,
        menu_class_title: [u16; 3],
    }
    let template = Template {
        header: DLGTEMPLATE {
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | DS_CENTER as u32,
            ..Default::default()
        },
        menu_class_title: [0; 3],
    };
    let dialog = Dialog {
        prompt: Arc::new(prompt),
        publish,
        worker: Cell::new(None),
        busy: Cell::new(false),
        verified: Cell::new(false),
        font: Cell::new(null_mut()),
        brush: unsafe { CreateSolidBrush(0x2b2b2b) },
        dpi: Cell::new(96),
    };
    let result = unsafe {
        DialogBoxIndirectParamW(
            GetModuleHandleW(null()),
            &template.header,
            null_mut(),
            Some(procedure),
            (&raw const dialog) as isize,
        )
    };
    // Never allow a callback into an unloaded host, even on forced window destruction.
    if let Some(worker) = dialog.worker.take() {
        let _ = worker.join();
    }
    unsafe {
        DeleteObject(dialog.font.get());
        DeleteObject(dialog.brush);
    }
    i32::from(result == IDOK as isize && dialog.verified.get())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_requires_dialog_metadata_and_rejects_old_password_entry() {
        extern "system" fn reject(_: *const u8, _: usize) -> i32 {
            -1
        }
        let input = b"{}";
        unsafe {
            assert_eq!(rd_admin_setup(input.as_ptr(), input.len(), reject), 0);
            assert_eq!(
                crate::protected_setup::rd_protected_setup(
                    4,
                    input.as_ptr(),
                    input.len(),
                    null(),
                    0,
                    null(),
                    0,
                    reject
                ),
                -3
            );
        }
    }
}
