//! Receiver dispatch after the host verifies authorization, focus and layout.
//! No input structures or Windows handles cross the managed boundary.
use std::sync::{LazyLock, Mutex};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SetCursorPos,
};

const TAG: usize = 0x5244_4247;
const MOVE: i32 = 0;
const DOWN: i32 = 1;
const UP: i32 = 2;
const CLICK: i32 = 3;
const WHEEL: i32 = 4;

fn key(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                dwExtraInfo: TAG,
                ..Default::default()
            },
        },
    }
}

fn mouse(dx: i32, dy: i32, flags: u32, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                dwExtraInfo: TAG,
                ..Default::default()
            },
        },
    }
}

fn prepare_key(vk: i32, scan: i32, extended: i32, up: i32, out: &mut INPUT) -> i32 {
    if !(8..=254).contains(&vk) {
        return -1;
    }
    if !(0..=255).contains(&scan) {
        return -2;
    }
    let extended = match extended {
        -1 => matches!(vk, 0x21..=0x28 | 0x2c..=0x2e | 0x5b..=0x5d | 0x6f | 0x90 | 0xa3 | 0xa5),
        0 => false,
        1 => true,
        _ => return -3,
    };
    if !matches!(up, 0 | 1) {
        return -3;
    }
    let flags = (u32::from(up == 1) * KEYEVENTF_KEYUP)
        | (u32::from(scan != 0) * KEYEVENTF_SCANCODE)
        | (u32::from(extended) * KEYEVENTF_EXTENDEDKEY);
    *out = key(vk as u16, scan as u16, flags);
    1
}

fn prepare_text(units: &[u16]) -> Vec<INPUT> {
    let mut events = vec![INPUT::default(); 2 * units.len()];
    for (pair, &unit) in events.as_chunks_mut::<2>().0.iter_mut().zip(units) {
        pair[0] = key(0, unit, KEYEVENTF_UNICODE);
        pair[1] = key(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
    }
    events
}

#[derive(Default)]
struct Bounds {
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

// Shared clicks include the move and both button edges in one OS call.
// An ordinary click uses two edges after the cursor has been positioned.
fn prepare_pointer(
    kind: i32,
    button: i32,
    delta: i32,
    x: i32,
    y: i32,
    bounds: &Bounds,
    out: &mut [INPUT; 3],
) -> i32 {
    let shared = bounds.width > 0 && bounds.height > 0;
    let n = usize::from(shared);
    if shared {
        let axis = |value: i32, origin: i32, length: i32| {
            (((i64::from(value) - i64::from(origin)) * 65536 + 32768) / i64::from(length)) as i32
        };
        out[0] = mouse(
            axis(x, bounds.left, bounds.width),
            axis(y, bounds.top, bounds.height),
            MOUSEEVENTF_MOVE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_ABSOLUTE,
            0,
        );
        if kind == MOVE {
            return 1;
        }
    } else if bounds.width != 0 || bounds.height != 0 {
        return 0;
    }
    let flag = match (kind, button) {
        (DOWN | CLICK, 1) => MOUSEEVENTF_LEFTDOWN,
        (DOWN | CLICK, 2) => MOUSEEVENTF_RIGHTDOWN,
        (DOWN | CLICK, 3) => MOUSEEVENTF_MIDDLEDOWN,
        (UP, 1) => MOUSEEVENTF_LEFTUP,
        (UP, 2) => MOUSEEVENTF_RIGHTUP,
        (UP, 3) => MOUSEEVENTF_MIDDLEUP,
        (WHEEL, _) => MOUSEEVENTF_WHEEL,
        _ => return 0,
    };
    let data = if kind == WHEEL {
        delta.clamp(-1200, 1200) as u32
    } else {
        0
    };
    out[n] = mouse(0, 0, flag, data);
    if kind == CLICK {
        out[n + 1] = mouse(0, 0, flag << 1, 0);
        return n as i32 + 2;
    }
    n as i32 + 1
}

// 247 virtual keys plus three mouse buttons. The low byte identifies the
// press, the next two retain its original scan code and flags for key-up.
#[derive(Default, Copy, Clone)]
struct Press {
    id: u8,
    scan: u8,
    flags: u8,
}

struct Held {
    count: u32,
    presses: [Press; 250],
}

fn record(held: &mut Held, event: &INPUT) {
    let (id, scan, flags, up) = match event.r#type {
        INPUT_KEYBOARD => {
            let k = unsafe { event.Anonymous.ki };
            if !(8..=254).contains(&k.wVk) || k.wScan > 255 || k.dwFlags & !11 != 0 {
                return;
            }
            (
                k.wVk as u8,
                k.wScan as u8,
                k.dwFlags as u8,
                k.dwFlags & KEYEVENTF_KEYUP != 0,
            )
        }
        INPUT_MOUSE => {
            let flags = unsafe { event.Anonymous.mi.dwFlags };
            let id = match flags {
                MOUSEEVENTF_LEFTDOWN | MOUSEEVENTF_LEFTUP => 1,
                MOUSEEVENTF_RIGHTDOWN | MOUSEEVENTF_RIGHTUP => 2,
                MOUSEEVENTF_MIDDLEDOWN | MOUSEEVENTF_MIDDLEUP => 3,
                _ => return,
            };
            (
                id,
                0,
                0,
                matches!(
                    flags,
                    MOUSEEVENTF_LEFTUP | MOUSEEVENTF_RIGHTUP | MOUSEEVENTF_MIDDLEUP
                ),
            )
        }
        _ => return,
    };
    let n = held.count as usize;
    let Some(presses) = held.presses.get_mut(..n) else {
        return;
    };
    let slot = presses.iter().position(|p| p.id == id).unwrap_or(n);
    if up {
        if slot < n {
            presses.copy_within(slot + 1.., slot);
            held.count -= 1;
            presses[n - 1] = Press::default();
        }
    } else if let Some(p) = held.presses.get_mut(slot) {
        *p = Press { id, scan, flags };
        held.count += u32::from(slot == n);
    }
}

// Snapshot in key-then-button order. The caller acknowledges each release
// separately; a refused release remains pending for the next watchdog tick.
fn pending_releases(held: &Held, out: &mut [INPUT; 250]) -> i32 {
    let Some(presses) = held.presses.get(..held.count as usize) else {
        return -1;
    };
    let mut i = 0;
    for k in presses.iter().filter(|p| p.id >= 8) {
        out[i] = key(
            k.id.into(),
            k.scan.into(),
            u32::from(k.flags) | KEYEVENTF_KEYUP,
        );
        i += 1;
    }
    for button in presses.iter().filter(|p| p.id <= 3) {
        let flags = match button.id {
            1 => MOUSEEVENTF_LEFTUP,
            2 => MOUSEEVENTF_RIGHTUP,
            3 => MOUSEEVENTF_MIDDLEUP,
            _ => return -1,
        };
        out[i] = mouse(0, 0, flags, 0);
        i += 1;
    }
    i as i32
}

// Called synchronously on the desktop chosen and authorized by the host.
// Retain only successful ordinary presses. Shared drags use the separate
// cursor owner and must never be released by the ordinary key watchdog.
static HELD: LazyLock<Mutex<Held>> = LazyLock::new(|| {
    Mutex::new(Held {
        count: 0,
        presses: [Press::default(); 250],
    })
});

fn dispatch(events: &[INPUT]) -> bool {
    unsafe {
        SendInput(
            events.len() as u32,
            events.as_ptr(),
            size_of::<INPUT>() as i32,
        ) == events.len() as u32
    }
}

fn tracked(event: &INPUT) -> i32 {
    if !dispatch(std::slice::from_ref(event)) {
        return 0;
    }
    record(&mut HELD.lock().unwrap(), event);
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_input_send_key(vk: i32, scan: i32, extended: i32, up: i32) -> i32 {
    let mut event = INPUT::default();
    match prepare_key(vk, scan, extended, up, &mut event) {
        1 => tracked(&event),
        error => error,
    }
}

/// # Safety
/// The caller pins len UTF-16 code units for this call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_input_send_text(text: *const u16, len: i32) -> i32 {
    if text.is_null() || !(1..=8192).contains(&len) {
        return -1;
    }
    let units = unsafe { std::slice::from_raw_parts(text, len as usize) };
    let mut events = prepare_text(units);
    let sent = dispatch(&events);
    // These UTF-16 values may contain private text.
    for event in &mut events {
        unsafe {
            zeroize::Zeroize::zeroize(&mut event.Anonymous.ki.wScan);
        }
    }
    i32::from(sent)
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_input_send_pointer(
    kind: i32,
    button: i32,
    delta: i32,
    x: i32,
    y: i32,
    shared: i32,
) -> i32 {
    let mut events = [INPUT::default(); 3];
    let shared = shared != 0;
    let bounds = if shared {
        // The overlay also calls this for button release and local cursor
        // restoration. It only needs the virtual desktop metrics.
        let screen = unsafe {
            Bounds {
                left: GetSystemMetrics(SM_XVIRTUALSCREEN),
                top: GetSystemMetrics(SM_YVIRTUALSCREEN),
                width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
                height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
            }
        };
        if screen.width <= 0 || screen.height <= 0 {
            return 0;
        }
        screen
    } else {
        Bounds::default()
    };
    if !shared && kind == MOVE {
        return i32::from(unsafe { SetCursorPos(x, y) } != 0);
    }
    let count = prepare_pointer(kind, button, delta, x, y, &bounds, &mut events);
    if count <= 0 {
        return -1;
    }
    if !shared {
        if unsafe { SetCursorPos(x, y) } == 0 {
            return 0;
        }
        if count == 1 {
            return tracked(&events[0]);
        }
    }
    i32::from(dispatch(&events[..count as usize]))
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_input_pending() -> i32 {
    i32::from(HELD.lock().unwrap().count != 0)
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_input_release() -> i32 {
    let mut events = [INPUT::default(); 250];
    let count = pending_releases(&HELD.lock().unwrap(), &mut events);
    if count < 0 {
        return -1;
    }
    for event in &events[..count as usize] {
        tracked(event);
    }
    i32::from(rd_input_pending() == 0)
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_input_press(vk: i32) -> i32 {
    if !matches!(vk, 13 | 32) {
        return -1;
    }
    i32::from(dispatch(&[
        key(vk as u16, 0, 0),
        key(vk as u16, 0, KEYEVENTF_KEYUP),
    ]))
}

fn chord_keys(chord: &str) -> Option<Vec<u16>> {
    let upper = chord.to_ascii_uppercase();
    let mut parts = upper.split('+');
    let last = parts.next_back()?;
    let mut keys = Vec::with_capacity(4);
    for modifier in parts {
        let vk = match modifier {
            "SHIFT" => 16,
            "CTRL" => 17,
            "ALT" => 18,
            _ => return None,
        };
        if keys.contains(&vk) {
            return None;
        }
        keys.push(vk);
    }
    keys.push(match last {
        "ENTER" => 13,
        "TAB" => 9,
        "ESCAPE" => 27,
        "BACKSPACE" => 8,
        "DELETE" => 46,
        "LEFT" => 37,
        "RIGHT" => 39,
        "UP" => 38,
        "DOWN" => 40,
        "SPACE" => 32,
        letter if matches!(letter.as_bytes(), [b'A'..=b'Z']) => u16::from(letter.as_bytes()[0]),
        function => {
            let digits = function.strip_prefix('F')?;
            if !digits.bytes().all(|c| c.is_ascii_digit()) || digits.starts_with('0') {
                return None;
            }
            let n = digits.parse::<u16>().ok()?;
            if !(1..=12).contains(&n) {
                return None;
            }
            111 + n
        }
    });
    Some(keys)
}

/// # Safety
/// The caller pins len UTF-16 code units. Validation precedes the host's
/// foreground-window check and dispatch is only requested after it succeeds.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_input_chord(text: *const u16, len: i32, send: i32) -> i32 {
    if text.is_null() || !(1..=32).contains(&len) || !matches!(send, 0 | 1) {
        return -1;
    }
    let units = unsafe { std::slice::from_raw_parts(text, len as usize) };
    let Some(keys) = String::from_utf16(units).ok().and_then(|s| chord_keys(&s)) else {
        return -1;
    };
    if send == 0 {
        return 1;
    }
    let events = keys
        .iter()
        .map(|&vk| key(vk, 0, 0))
        .chain(keys.iter().rev().map(|&vk| key(vk, 0, KEYEVENTF_KEYUP)))
        .collect::<Vec<_>>();
    i32::from(dispatch(&events))
}

const APPLY: i32 = 1;
const SEND: i32 = 2;
const FOCUS: i32 = 4;
const RESTORE: i32 = 8;
const HOLD: i32 = 16;
const RELEASE: i32 = 32;

// The first local or remote drag owns the cursor. A competing click is
// dropped, never deferred until a different desktop or window has focus.
#[unsafe(no_mangle)]
pub extern "system" fn rd_input_gesture(
    kind: i32,
    button: i32,
    local: i32,
    remote: i32,
    held: i32,
) -> i32 {
    if local != 0 || (kind == CLICK && remote != 0) {
        return if kind == MOVE { APPLY } else { 0 };
    }
    let focus = if button == 1 && remote == 0 { FOCUS } else { 0 };
    match kind {
        CLICK => APPLY | SEND | RESTORE | focus,
        DOWN => APPLY | SEND | HOLD | focus,
        UP if held == 1 => APPLY | SEND | RELEASE | if remote == 1 { RESTORE } else { 0 },
        MOVE if remote > 0 => APPLY | SEND,
        WHEEL if remote == 0 => APPLY | SEND | RESTORE,
        _ => APPLY,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_codes_text_and_failed_releases_preserve_original_keys() {
        let mut held = Held {
            count: 0,
            presses: [Press::default(); 250],
        };
        let mut event = INPUT::default();
        assert_eq!(prepare_key(7, 0, -1, 0, &mut event), -1);
        assert_eq!(prepare_key(255, 0, -1, 0, &mut event), -1);
        assert_eq!(prepare_key(33, 256, -1, 0, &mut event), -2);
        assert_eq!(prepare_key(0x24, 0x47, -1, 0, &mut event), 1);
        assert_eq!(unsafe { event.Anonymous.ki.dwFlags }, 9);
        record(&mut held, &event);
        record(&mut held, &event);
        record(&mut held, &mouse(0, 0, MOUSEEVENTF_RIGHTDOWN, 0));
        let mut releases = [INPUT::default(); 250];
        assert_eq!(pending_releases(&held, &mut releases), 2);
        let k = unsafe { releases[0].Anonymous.ki };
        assert_eq!(
            (k.wVk, k.wScan, k.dwFlags, k.dwExtraInfo),
            (0x24, 0x47, 11, TAG)
        );
        assert_eq!(
            unsafe { releases[1].Anonymous.mi.dwFlags },
            MOUSEEVENTF_RIGHTUP
        );
        record(&mut held, &releases[1]);
        assert_eq!(pending_releases(&held, &mut releases), 1);
        record(&mut held, &releases[0]);
        assert_eq!(held.count, 0);

        let units = [0x00e9, 0xd83d, 0xde00];
        let text = prepare_text(&units);
        for (i, event) in text.iter().enumerate() {
            let k = unsafe { event.Anonymous.ki };
            assert_eq!(
                (k.wVk, k.wScan, k.dwFlags),
                (0, units[i / 2], if i % 2 == 0 { 4 } else { 6 })
            );
        }
    }

    #[test]
    fn chords_and_ordinary_clicks_stay_within_the_supported_actions() {
        assert_eq!(chord_keys("ctrl+ALT+shift+f12").unwrap(), [17, 18, 16, 123]);
        assert_eq!(chord_keys("A").unwrap(), [65]);
        for invalid in [
            "",
            "ALT",
            "A+CTRL",
            "CTRL+CTRL+A",
            "F0",
            "F01",
            "F13",
            "F+2",
            "A+B",
        ] {
            assert_eq!(chord_keys(invalid), None);
        }
        let mut events = [INPUT::default(); 3];
        let bounds = Bounds {
            left: 0,
            top: 0,
            width: 0,
            height: 0,
        };
        assert_eq!(prepare_pointer(CLICK, 1, 0, 0, 0, &bounds, &mut events), 2);
        assert_eq!(
            unsafe { events[0].Anonymous.mi.dwFlags },
            MOUSEEVENTF_LEFTDOWN
        );
        assert_eq!(
            unsafe { events[1].Anonymous.mi.dwFlags },
            MOUSEEVENTF_LEFTUP
        );
    }

    #[test]
    fn negative_monitor_click_and_competing_drags() {
        let bounds = Bounds {
            left: -1920,
            top: -100,
            width: 3840,
            height: 1080,
        };
        let mut events = [INPUT::default(); 3];
        assert_eq!(
            prepare_pointer(CLICK, 1, 0, -1920, -100, &bounds, &mut events),
            3
        );
        let start = unsafe { events[0].Anonymous.mi };
        assert_eq!(
            (start.dx, start.dy, start.dwFlags, start.dwExtraInfo),
            (8, 30, 0xc001, TAG)
        );
        assert_eq!(
            unsafe { events[1].Anonymous.mi.dwFlags },
            MOUSEEVENTF_LEFTDOWN
        );
        assert_eq!(
            unsafe { events[2].Anonymous.mi.dwFlags },
            MOUSEEVENTF_LEFTUP
        );
        assert_eq!(
            prepare_pointer(WHEEL, 0, -9999, 0, 0, &bounds, &mut events),
            2
        );
        assert_eq!(unsafe { events[1].Anonymous.mi.mouseData } as i32, -1200);
        assert_eq!(rd_input_gesture(CLICK, 1, 1, 0, 0), 0);
        assert_eq!(rd_input_gesture(CLICK, 1, 0, 1, 0), 0);
        assert_eq!(
            rd_input_gesture(DOWN, 1, 0, 0, 0),
            APPLY | SEND | FOCUS | HOLD
        );
        assert_eq!(rd_input_gesture(MOVE, 1, 0, 1, 1), APPLY | SEND);
        assert_eq!(
            rd_input_gesture(UP, 1, 0, 1, 1),
            APPLY | SEND | RESTORE | RELEASE
        );
        assert_eq!(rd_input_gesture(UP, 2, 0, 1, 0), APPLY);
    }
}
