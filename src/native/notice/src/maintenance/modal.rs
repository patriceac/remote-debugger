//! Same-thread modal host for both maintenance pages. The model stays with
//! the signed caller. No callback, command or HWND is saved across requests.
use super::*;
use windows_sys::Win32::UI::Accessibility::HIGHCONTRASTW;
use windows_sys::Win32::UI::Controls::Dialogs::*;

use std::ffi::c_void;

fn high_contrast() -> bool {
    let mut contrast = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            (&raw mut contrast).cast(),
            0,
        )
    };
    ok != 0 && contrast.dwFlags & 1 != 0
}

type Step = unsafe extern "system" fn(*mut c_void, u64, *const u8, usize, *mut *const u8) -> i32;
type Dark = extern "system" fn() -> i32;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Reply {
    view: Option<Display>,
    confirm: Option<String>,
    child: Option<Display>,
    focus: bool,
    pick: Option<String>,
    done: bool,
}

struct Driver {
    page: *mut c_void,
    step: Step,
    dark: Dark,
}

const REFRESH: u64 = 11;
const SHOWN: u64 = 12;
const FILE_SELECTED: u64 = 13;
struct Modal {
    owner: HWND,
    shade: HWND,
    host: HWND,
    token: u64,
    disabled: bool,
}

impl Drop for Modal {
    fn drop(&mut self) {
        unsafe {
            if self.token != 0 {
                remove(self.token);
            }
            if self.disabled && local(self.owner) {
                EnableWindow(self.owner, 1);
            }
            if local(self.host) {
                DestroyWindow(self.host);
            }
            if local(self.shade) {
                DestroyWindow(self.shade);
            }
            if self.disabled && local(self.owner) {
                SetActiveWindow(self.owner);
            }
        }
    }
}

unsafe extern "system" fn shade_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    unsafe {
        if msg == WM_PAINT {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            let brush = CreateSolidBrush(0x00321b0d);
            FillRect(dc, &paint.rcPaint, brush);
            DeleteObject(brush);
            EndPaint(hwnd, &paint);
            return 0;
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

impl Modal {
    fn create(owner: HWND, display: Rc<Display>) -> Option<Self> {
        if !local(owner) {
            return None;
        }
        let mut modal = Self {
            owner,
            shade: null_mut(),
            host: null_mut(),
            token: 0,
            disabled: false,
        };
        unsafe {
            let mut r = RECT::default();
            let mut origin = POINT::default();
            if IsWindowEnabled(owner) == 0
                || GetClientRect(owner, &mut r) == 0
                || ClientToScreen(owner, &mut origin) == 0
            {
                return None;
            }
            modal.shade = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                null(),
                WS_POPUP | WS_DISABLED,
                origin.x,
                origin.y,
                r.right,
                r.bottom,
                owner,
                null_mut(),
                null_mut(),
                null(),
            );
            if modal.shade.is_null()
                || SetWindowSubclass(modal.shade, Some(shade_proc), 1, 0) == 0
                || SetLayeredWindowAttributes(modal.shade, 0, 102, LWA_ALPHA) == 0
            {
                return None;
            }
            let title = wide(&format!("{} · {}", display.title, display.target));
            modal.host = CreateWindowExW(
                WS_EX_CONTROLPARENT | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                title.as_ptr(),
                WS_POPUP | WS_CLIPCHILDREN,
                origin.x,
                origin.y,
                0,
                0,
                modal.shade,
                null_mut(),
                null_mut(),
                null(),
            );
            if modal.host.is_null() {
                return None;
            }
            modal.token = Dialog::open(modal.host, owner, display)?;
            if GetClientRect(modal.host, &mut r) == 0 {
                return None;
            }
            let diameter = (r.right * 20 + 337) / 674;
            let region = CreateRoundRectRgn(0, 0, r.right + 1, r.bottom + 1, diameter, diameter);
            if region.is_null() {
                return None;
            }
            if SetWindowRgn(modal.host, region, 0) == 0 {
                DeleteObject(region);
                return None;
            }
        }
        Some(modal)
    }

    fn run(&mut self, driver: &Driver, child: bool) -> Option<()> {
        let dialog = lookup(self.token)?;
        unsafe {
            if SetTimer(self.host, 1, 30, None) == 0 {
                return None;
            }
            self.disabled = true;
            EnableWindow(self.owner, 0);
            ShowWindow(self.shade, SW_SHOWNOACTIVATE);
            ShowWindow(self.host, SW_SHOW);
            if child && driver.advance(&dialog, SHOWN, true)? {
                return Some(());
            }
            let mut msg = MSG::default();
            while local(self.host) && local(self.owner) {
                let result = GetMessageW(&mut msg, null_mut(), 0, 0);
                if result <= 0 {
                    if result == 0 {
                        PostQuitMessage(msg.wParam as i32);
                    }
                    return None;
                }
                if msg.hwnd == self.host && msg.message == WM_TIMER && msg.wParam == 1 {
                    if IsWindowEnabled(self.host) != 0 {
                        match dialog.poll() {
                            FAILURE => return None,
                            CANCEL => return (!child).then_some(()),
                            action if driver.advance(&dialog, action, child)? => return Some(()),
                            _ => {}
                        }
                    }
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        None
    }
}

impl Driver {
    fn request(&self, action: u64, input: &str) -> Option<Reply> {
        let mut data = null();
        let size =
            unsafe { (self.step)(self.page, action, input.as_ptr(), input.len(), &mut data) };
        if size == 0 {
            return Some(Reply::default());
        }
        let size = usize::try_from(size).ok()?;
        if data.is_null() || size > MAX_SIZE {
            return None;
        }
        // The next step, including a nested page, can replace this buffer.
        serde_json::from_slice(unsafe { std::slice::from_raw_parts(data, size) }).ok()
    }

    fn show(&self, owner: HWND, display: Display, child: bool) -> Option<()> {
        let mut display = display.validated()?;
        if display.add.is_some() != child {
            return None;
        }
        display.dark = (self.dark)() != 0;
        display.high_contrast = high_contrast();
        Modal::create(owner, Rc::new(display))?.run(self, child)
    }

    // Only the active page polls the model. A nested loop runs synchronously
    // with its parent disabled until the child finishes or is cancelled.
    fn advance(&self, dialog: &Dialog, action: u64, child: bool) -> Option<bool> {
        let mut reply = if child && action == FIND {
            self.request(action, &dialog.query_text()?)?
        } else {
            self.request(action, "")?
        };
        if !child {
            if let Some(message) = reply.confirm {
                let title = wide(&dialog.current.borrow().title);
                let answer = unsafe {
                    MessageBoxW(
                        dialog.host,
                        wide(&message).as_ptr(),
                        title.as_ptr(),
                        MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
                    )
                };
                reply = self.request(if answer == IDYES { 7 } else { 8 }, "")?;
            } else if let Some(view) = reply.child {
                // A failed create, lost window or quit must release the child
                // model just like an explicit Close. Done already released it.
                if self.show(dialog.host, view, true).is_none() {
                    self.request(CANCEL, "")?;
                }
                reply = self.request(REFRESH, "")?;
            }
        }
        loop {
            if reply.done {
                return child.then_some(true);
            }
            let dark = (self.dark)() != 0;
            let contrast = high_contrast();
            let current = dialog.current.borrow().clone();
            let update = match reply.view {
                Some(view) => Some(view.validated()?),
                None if (current.dark, current.high_contrast) != (dark, contrast) => {
                    Some((*current).clone())
                }
                None => None,
            };
            if let Some(mut view) = update {
                view.dark = dark;
                view.high_contrast = contrast;
                if !dialog.present(Rc::new(view), false) {
                    return None;
                }
            }
            if child && reply.focus {
                dialog.focus_query();
            }
            let Some(label) = reply.pick else {
                return Some(false);
            };
            if !child || label.contains('\0') || !dialog.valid() {
                return None;
            }
            let title = dialog.current.borrow().second.clone();
            let path = browse(dialog.host, &title, &label)?;
            reply = self.request(FILE_SELECTED, &path)?;
        }
    }
}

fn browse(owner: HWND, title: &str, label: &str) -> Option<String> {
    let title = wide(title);
    let filter = wide(&format!("{label}\0*.exe;*.msi;*.msix\0"));
    let mut path = vec![0u16; 32768];
    let mut picker = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFile: path.as_mut_ptr(),
        nMaxFile: path.len() as u32,
        lpstrFilter: filter.as_ptr(),
        nFilterIndex: 1,
        lpstrTitle: title.as_ptr(),
        Flags: OFN_EXPLORER
            | OFN_NOCHANGEDIR
            | OFN_FILEMUSTEXIST
            | OFN_PATHMUSTEXIST
            | OFN_HIDEREADONLY,
        ..Default::default()
    };
    if unsafe { GetOpenFileNameW(&mut picker) } == 0 {
        return Some(String::new());
    }
    let end = path.iter().position(|&c| c == 0)?;
    String::from_utf16(&path[..end]).ok()
}

/// # Safety
/// The caller lends an exclusive page and both callbacks until return. Step
/// lends its UTF-8 output for the returned byte count until the next call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_maintenance_run(
    owner: HWND,
    page: *mut c_void,
    step: Option<Step>,
    dark: Option<Dark>,
) -> u32 {
    let run = || {
        if page.is_null() || !local(owner) {
            return None;
        }
        let driver = Driver {
            page,
            step: step?,
            dark: dark?,
        };
        driver.show(owner, driver.request(0, "")?.view?, false)
    };
    u32::from(guard(run).is_some())
}

#[cfg(test)]
mod tests {
    use super::super::tests::{parse, sample};
    use super::*;

    fn hidden_owner() -> HWND {
        unsafe {
            CreateWindowExW(
                0,
                w!("STATIC"),
                null(),
                WS_POPUP,
                0,
                0,
                900,
                800,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        }
    }

    #[test]
    fn failed_child_is_cancelled_before_parent_refresh() {
        struct Model {
            calls: Vec<u64>,
            reply: Vec<u8>,
        }
        unsafe extern "system" fn step(
            page: *mut c_void,
            action: u64,
            _: *const u8,
            _: usize,
            data: *mut *const u8,
        ) -> i32 {
            let model = unsafe { &mut *page.cast::<Model>() };
            model.calls.push(action);
            if action != PICK {
                return 0;
            }
            unsafe { *data = model.reply.as_ptr() };
            model.reply.len() as i32
        }
        extern "system" fn dark() -> i32 {
            1
        }
        // A parent-shaped display cannot be used to open the picker.
        let mut model = Model {
            calls: vec![],
            reply: serde_json::to_vec(&serde_json::json!({"child":sample()})).unwrap(),
        };
        let driver = Driver {
            page: (&raw mut model).cast(),
            step,
            dark,
        };
        let owner = hidden_owner();
        let parent = Modal::create(owner, Rc::new(parse(&sample()).unwrap())).unwrap();
        let dialog = lookup(parent.token).unwrap();
        assert_eq!(driver.advance(&dialog, PICK, false), Some(false));
        assert_eq!(model.calls, [PICK, CANCEL, REFRESH]);
        assert!(dialog.current.borrow().dark);
        drop(parent);
        unsafe { DestroyWindow(owner) };
    }

    #[test]
    fn hidden_modal_owns_and_releases_both_windows_and_controls() {
        let display = || Rc::new(parse(&sample()).unwrap());
        unsafe {
            let owner = hidden_owner();
            assert!(!owner.is_null());
            let outer = Modal::create(owner, display()).unwrap();
            let inner = Modal::create(outer.host, display()).unwrap();
            for state in [&outer, &inner] {
                assert!(lookup(state.token).is_some());
                assert_eq!(GetWindow(state.host, GW_OWNER), state.shade);
                assert_eq!(GetWindow(state.shade, GW_OWNER), state.owner);
                assert_eq!(IsWindowVisible(state.host), 0);
            }
            let child = inner.host;
            drop(inner);
            assert_eq!(IsWindow(child), 0);
            assert!(local(outer.host));
            let (host, shade, token) = (outer.host, outer.shade, outer.token);
            drop(outer);
            assert!(lookup(token).is_none());
            assert_eq!(IsWindow(host), 0);
            assert_eq!(IsWindow(shade), 0);
            assert_ne!(IsWindowEnabled(owner), 0);
            DestroyWindow(owner);
        }
    }
}
