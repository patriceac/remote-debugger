//! Same-thread modal host for both maintenance pages. The model stays with
//! the signed caller. No callback, command or HWND is saved across requests.
use super::*;
use windows_sys::Win32::UI::Accessibility::HIGHCONTRASTW;
use windows_sys::Win32::UI::Controls::Dialogs::*;

#[unsafe(no_mangle)]
pub extern "system" fn rd_maintenance_contrast() -> i32 {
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
    i32::from(ok != 0 && contrast.dwFlags & 1 != 0)
}

type Tick = extern "system" fn(HWND, u64) -> i32;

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

    fn run(&mut self, tick: Tick) -> bool {
        unsafe {
            if SetTimer(self.host, 1, 30, None) == 0 {
                return false;
            }
            self.disabled = true;
            EnableWindow(self.owner, 0);
            ShowWindow(self.shade, SW_SHOWNOACTIVATE);
            ShowWindow(self.host, SW_SHOW);
            if tick(self.host, self.token) == 0 {
                return true;
            }
            let mut msg = MSG::default();
            while local(self.host) && local(self.owner) {
                let result = GetMessageW(&mut msg, null_mut(), 0, 0);
                if result <= 0 {
                    if result == 0 {
                        PostQuitMessage(msg.wParam as i32);
                    }
                    return false;
                }
                if msg.hwnd == self.host && msg.message == WM_TIMER && msg.wParam == 1 {
                    if IsWindowEnabled(self.host) != 0 && tick(self.host, self.token) == 0 {
                        break;
                    }
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        true
    }
}

/// # Safety
/// Display bytes and the synchronous model callback must remain valid until return.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_maintenance_modal(
    owner: HWND,
    bytes: *const u8,
    size: u32,
    tick: Tick,
) -> u32 {
    guard(|| {
        let Some(mut modal) = unsafe { read(bytes, size) }.and_then(|d| Modal::create(owner, d))
        else {
            return 0;
        };
        u32::from(modal.run(tick))
    })
}

/// # Safety
/// Both strings must remain NUL-terminated and valid through MessageBoxW.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_maintenance_confirm(
    token: u64,
    message: *const u16,
    title: *const u16,
) -> i32 {
    guard(|| {
        let Some(dialog) = lookup(token).filter(|d| d.valid()) else {
            return 0;
        };
        i32::from(
            unsafe {
                MessageBoxW(
                    dialog.host,
                    message,
                    title,
                    MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
                )
            } == IDYES,
        )
    })
}

/// # Safety
/// Title and filter are terminated UTF-16 strings. The filter has a double NUL.
/// The caller lends a writable buffer for exactly 32768 UTF-16 units.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_maintenance_browse(
    token: u64,
    title: *const u16,
    filter: *const u16,
    path: *mut u16,
) -> i32 {
    guard(|| {
        let Some(dialog) = lookup(token).filter(|d| d.valid()) else {
            return 0;
        };
        if path.is_null() || dialog.edit.is_none() {
            return 0;
        }
        let mut picker = OPENFILENAMEW {
            lStructSize: size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: dialog.host,
            lpstrFile: path,
            nMaxFile: 32768,
            lpstrFilter: filter,
            nFilterIndex: 1,
            lpstrTitle: title,
            Flags: OFN_EXPLORER
                | OFN_NOCHANGEDIR
                | OFN_FILEMUSTEXIST
                | OFN_PATHMUSTEXIST
                | OFN_HIDEREADONLY,
            ..Default::default()
        };
        unsafe { GetOpenFileNameW(&mut picker) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hidden_modal_owns_and_releases_both_windows_and_controls() {
        let display = || {
            Rc::new(
                Display::parse(&serde_json::to_vec(&super::super::tests::sample()).unwrap())
                    .unwrap(),
            )
        };
        unsafe {
            let owner = CreateWindowExW(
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
            );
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
