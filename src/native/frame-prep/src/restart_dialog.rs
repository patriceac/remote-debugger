//! Presentation only. The edit control stays in the host and reports only
//! whether it is empty. The returned localization keys have static lifetimes.
use std::ffi::c_char;

const OPEN: i32 = 0;
const TOGGLE: i32 = 1;
const REFRESH: i32 = 2;
const PASSWORD: i32 = 1;
const PIN: i32 = 2;

#[repr(C)]
#[derive(Default)]
pub struct View {
    expanded: i32,
    pin: i32,
    status: *const c_char,
    hint: *const c_char,
    change: *const c_char,
    label: *const c_char,
    outcome: *const c_char,
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_restart_dialog(
    view: &mut View,
    saved: i32,
    event: i32,
    pin: i32,
    filled: i32,
) {
    let (status, hint) = match saved {
        PIN => (c"SavedPin", c"KeepPin"),
        PASSWORD => (c"SavedPassword", c"KeepPassword"),
        _ => (c"NoSavedSignIn", c"WithoutCredential"),
    };
    let known = matches!(saved, PIN | PASSWORD);
    let expanded = match event {
        OPEN => !known,
        TOGGLE => view.expanded == 0,
        REFRESH => view.expanded != 0,
        _ => return,
    };
    let use_pin = if event == OPEN || !expanded {
        saved == PIN
    } else {
        pin != 0
    };
    let label = match (known, use_pin) {
        (true, true) => c"NewPinLabel",
        (true, false) => c"NewPasswordLabel",
        (false, true) => c"PinLabel",
        (false, false) => c"PasswordLabel",
    };
    view.expanded = i32::from(expanded);
    view.pin = i32::from(use_pin);
    view.status = status.as_ptr();
    view.hint = hint.as_ptr();
    view.change = if known {
        c"ChangeSavedSignIn"
    } else {
        c"AddSavedSignIn"
    }
    .as_ptr();
    view.label = label.as_ptr();
    view.outcome = if known || expanded && filled != 0 {
        c"AutomaticResult"
    } else {
        c"LockedResult"
    }
    .as_ptr();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_defaults_and_collapsed_outcomes() {
        let mut v = View::default();
        for saved in [0, PASSWORD, PIN] {
            rd_restart_dialog(&mut v, saved, OPEN, 0, 0);
            assert_eq!(v.expanded, i32::from(saved == 0));
            assert_eq!(v.pin, i32::from(saved == PIN));
            if saved != 0 {
                rd_restart_dialog(&mut v, saved, TOGGLE, i32::from(saved == PIN), 0);
            }
            rd_restart_dialog(&mut v, saved, REFRESH, 1, 1);
            assert_eq!(v.pin, 1);
            // SAFETY: all keys returned above are static C string literals.
            assert_eq!(
                unsafe { std::ffi::CStr::from_ptr(v.outcome) },
                c"AutomaticResult"
            );
            rd_restart_dialog(&mut v, saved, TOGGLE, 1, 1);
            assert_eq!(v.expanded, 0);
            assert_eq!(v.pin, i32::from(saved == PIN));
            // SAFETY: all keys returned above are static C string literals.
            let outcome = unsafe { std::ffi::CStr::from_ptr(v.outcome) };
            assert_eq!(
                outcome,
                if saved == 0 {
                    c"LockedResult"
                } else {
                    c"AutomaticResult"
                }
            );
        }
    }
}
