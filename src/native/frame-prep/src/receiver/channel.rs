//! Per-request routing. Inputs describe checks already made by the TLS,
//! Windows and consent adapters. A prior packet never authorizes the next.
const AUTHORIZED: u32 = 1;
const SHUTDOWN: u32 = 2;
const UPDATE_ONLY: u32 = 4;
const UPDATE_ALLOWED: u32 = 8;
const RESUMING: u32 = 16;
const SIGN_IN: u32 = 32;
const SIGN_IN_ALLOWED: u32 = 64;
const BOUND: u32 = 128;
const READY: u32 = 256;
const RETRY: u32 = 512;
const TOOLS: u32 = 1024;
const DESKTOP_ALLOWED: u32 = 2048;
const FOLLOW: u32 = 4096;
const PRESENCE: u32 = 8192;
const PHONE: u32 = 16384;

#[derive(Debug, PartialEq, Eq)]
#[repr(i32)]
enum Route {
    Deny,
    Shutdown,
    UpdateOnly,
    Release,
    Resume,
    SignIn,
    Switching,
    UserTools,
    ScreenOnly,
    Follow,
    Desktop,
    Local,
}

fn route(op: &[u8], facts: u32, requested: i64, current: i64, initial: i64) -> Route {
    let has = |mask| facts & mask == mask;
    if !has(AUTHORIZED) || facts > 0x7fff {
        return Route::Deny;
    }
    if has(SHUTDOWN) && matches!(op, b"session.heartbeat" | b"screen.stream") {
        return Route::Shutdown;
    }
    if has(UPDATE_ONLY) && !has(UPDATE_ALLOWED) {
        return Route::UpdateOnly;
    }
    if op == b"update.release" {
        return Route::Release;
    }
    if has(RESUMING)
        && !matches!(
            op,
            b"update.open"
                | b"update.resume"
                | b"update.cancel"
                | b"update.status"
                | b"power.resume"
                | b"power.cancelWait"
                | b"session.end"
                | b"revoke"
        )
    {
        return Route::Resume;
    }
    if has(SIGN_IN) && !has(SIGN_IN_ALLOWED) {
        return Route::SignIn;
    }
    if !has(BOUND)
        || matches!(
            op,
            b"session.heartbeat"
                | b"session.disconnect"
                | b"session.end"
                | b"revoke"
                | b"connection.candidates"
        )
    {
        return Route::Local;
    }
    let generation = current > 0 && (requested == current || requested == 0 && current == initial);
    let retry = !has(PHONE) && has(RETRY | DESKTOP_ALLOWED);
    if !(has(READY) && generation || retry) {
        return Route::Switching;
    }
    if has(TOOLS) && !has(PHONE) && !has(RESUMING) && !has(UPDATE_ONLY) && has(PRESENCE) {
        return Route::UserTools;
    }
    if !has(DESKTOP_ALLOWED) {
        return Route::ScreenOnly;
    }
    if !has(PHONE) && op == b"screen.stream" && requested > 0 && has(FOLLOW) {
        return Route::Follow;
    }
    if !has(PRESENCE) {
        return Route::Desktop;
    }
    Route::Local
}

/// # Safety
/// The host pins the operation's UTF-16 code units for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_receiver_route(
    name: *const u16,
    len: i32,
    facts: u32,
    requested: i64,
    current: i64,
    initial: i64,
) -> i32 {
    let mut op = [0u8; 128];
    let Some(name) = (unsafe { operation(name, len, &mut op) }) else {
        return Route::Deny as i32;
    };
    route(name.as_bytes(), facts, requested, current, initial) as i32
}

pub(super) unsafe fn operation(name: *const u16, len: i32, op: &mut [u8; 128]) -> Option<&str> {
    if name.is_null() || !(1..=128).contains(&len) {
        return None;
    }
    let units = unsafe { std::slice::from_raw_parts(name, len as usize) };
    for (out, &unit) in op.iter_mut().zip(units) {
        if !(1..=127).contains(&unit) {
            return None;
        }
        *out = unit as u8;
    }
    std::str::from_utf8(&op[..units.len()]).ok()
}

// The signed app supplies the live Windows console and phone capabilities.
// The network owner is never a substitute for an unverified desktop pipe.
#[unsafe(no_mangle)]
pub extern "system" fn rd_receiver_admit(flags: u32, requested: i64, attached: i64) -> i32 {
    const SERVICE: u32 = 1;
    const LOCAL_LIVE: u32 = 2;
    const DESKTOP: u32 = 4;
    const ENABLED: u32 = 8;
    const LIMITED: u32 = 16;
    const SCOPE: u32 = 32;
    const MOBILE: u32 = 64;
    const PRIVATE: u32 = 128;
    const MOBILE_OP: u32 = 256;
    const WORKER: u32 = 512;
    const PRESENCE: u32 = 1024;
    const SIGN_IN: u32 = 2048;
    let has = |mask| flags & mask == mask;
    if flags > 4095
        || has(SERVICE)
            && (!has(LOCAL_LIVE | DESKTOP)
                || attached <= 0
                || requested != 0 && requested != attached)
    {
        return 1;
    }
    if !has(ENABLED) {
        return 2;
    }
    if has(LIMITED) && !has(SCOPE) {
        return 3;
    }
    if has(MOBILE) && (!has(PRIVATE | MOBILE_OP) || has(WORKER) && (!has(PRESENCE) || has(SIGN_IN)))
    {
        return 4;
    }
    0
}

const INPUT: u32 = 1;
const UPDATE: u32 = 2;
const HEARTBEAT: u32 = 4;
const COMMAND: u32 = 8;

// Advertise the current console's capabilities in a heartbeat. These bits
// describe the UI only. Each subsequent request still passes admission.
#[unsafe(no_mangle)]
pub extern "system" fn rd_receiver_capabilities(facts: u32) -> u32 {
    const WORKER: u32 = 1;
    const BINDING: u32 = 2;
    const READY: u32 = 4;
    const REGISTERED: u32 = 8;
    const MOBILE: u32 = 16;
    const SHARED_TOOLS: u32 = 32;
    let has = |mask| facts & mask == mask;
    let screen_only = if has(BINDING) {
        !has(READY) || !has(REGISTERED) && !has(SHARED_TOOLS)
    } else {
        has(WORKER)
    };
    let commands = !has(MOBILE) && (has(SHARED_TOOLS) || !screen_only);
    u32::from(has(BINDING) && !has(MOBILE))
        | (u32::from(screen_only) << 1)
        | (u32::from(commands) << 2)
        | (u32::from(!has(SHARED_TOOLS)) << 3)
}

// One ordered reader owns this channel. Register cancellation once per
// granted role, but refresh its timeout on every subsequent request.
#[unsafe(no_mangle)]
pub extern "system" fn rd_receiver_bind(roles: &mut u32, kind: u32, open: i32) -> i32 {
    let seconds = match kind {
        INPUT | UPDATE => 43_200,
        HEARTBEAT => 15,
        COMMAND => 360,
        _ => return -1,
    };
    if *roles & kind != 0 {
        return seconds;
    }
    if open != 1 {
        return 0;
    }
    *roles |= kind;
    seconds | 0x10000
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_receiver_stream_seconds(request: i32, worker: i32, live: i32) -> i32 {
    if worker == 1 {
        3600
    } else {
        request.clamp(1, if live == 1 { 43_200 } else { 300 })
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_receiver_next(flags: u32) -> i32 {
    const SUCCESS: u32 = 16;
    const DISCONNECT: u32 = 32;
    const UPDATE_REPLY: u32 = 64;
    if flags > 127 || flags & DISCONNECT != 0 {
        return 0;
    }
    let keep = flags & (SUCCESS | COMMAND) == SUCCESS | COMMAND;
    let next = if flags & UPDATE_REPLY != 0 {
        flags & UPDATE != 0 || keep
    } else {
        flags & (INPUT | UPDATE | HEARTBEAT | COMMAND) != 0
            && (flags & SUCCESS != 0 || flags & (COMMAND | HEARTBEAT) == 0)
    };
    i32::from(next) | (i32::from(keep) << 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn heartbeat_tracks_the_current_desktop_and_controller() {
        for facts in 0..64 {
            let worker = facts & 1 != 0;
            let bound = facts & 2 != 0;
            let ready = facts & 4 != 0;
            let registered = facts & 8 != 0;
            let phone = facts & 16 != 0;
            let tools = facts & 32 != 0;
            let caps = rd_receiver_capabilities(facts);
            assert_eq!(caps & 1 != 0, bound && !phone);
            assert_eq!(
                caps & 2 != 0,
                if bound {
                    !ready || !registered && !tools
                } else {
                    worker
                }
            );
            assert_eq!(
                caps & 4 != 0,
                !phone && (tools || if bound { ready && registered } else { !worker })
            );
            assert_eq!(caps & 8 != 0, !tools);
        }
    }

    #[test]
    fn a_channel_renews_without_duplicating_grant_callbacks() {
        let mut roles = 0;
        assert_eq!(rd_receiver_bind(&mut roles, COMMAND, 0), 0);
        assert_eq!(rd_receiver_bind(&mut roles, COMMAND, 1), 0x10000 | 360);
        assert_eq!(rd_receiver_bind(&mut roles, COMMAND, 0), 360);
        assert_eq!(rd_receiver_bind(&mut roles, HEARTBEAT, 1), 0x10000 | 15);
        assert_eq!(rd_receiver_bind(&mut roles, HEARTBEAT, 1), 15);
        assert_eq!(rd_receiver_bind(&mut roles, INPUT | UPDATE, 1), -1);
        assert_eq!(roles, COMMAND | HEARTBEAT);
        assert_eq!(rd_receiver_stream_seconds(i32::MAX, 0, 0), 300);
        assert_eq!(rd_receiver_stream_seconds(i32::MAX, 0, 1), 43200);
        assert_eq!(rd_receiver_stream_seconds(1, 1, 1), 3600);
    }
    #[test]
    fn stale_and_mobile_requests_cannot_follow_a_switched_desktop() {
        let flags = AUTHORIZED | BOUND | READY | DESKTOP_ALLOWED | FOLLOW;
        assert_eq!(route(b"screen.stream", flags, 4, 5, 4), Route::Switching);
        assert_eq!(
            route(b"screen.stream", flags | PHONE | RETRY, 4, 5, 4),
            Route::Switching
        );
        assert_eq!(route(b"screen.stream", flags, 5, 5, 4), Route::Follow);
        assert_eq!(
            route(b"screen.stream", flags | PHONE, 5, 5, 4),
            Route::Desktop
        );
        assert_eq!(
            route(b"screen.stream", flags | RESUMING, 5, 5, 4),
            Route::Resume
        );
        assert_eq!(
            route(b"screen.stream", flags | UPDATE_ONLY, 5, 5, 4),
            Route::UpdateOnly
        );
        assert_eq!(
            route(b"screen.stream", flags | SIGN_IN, 5, 5, 4),
            Route::SignIn
        );
        assert_eq!(
            route(b"screen.stream", flags | SHUTDOWN, 5, 5, 4),
            Route::Shutdown
        );
        assert_eq!(
            route(b"screen.stream", flags & !AUTHORIZED, 5, 5, 4),
            Route::Deny
        );
        assert_eq!(
            route(
                b"status",
                AUTHORIZED | BOUND | READY | TOOLS | PRESENCE,
                5,
                5,
                4
            ),
            Route::UserTools
        );
        assert_eq!(
            route(b"status", AUTHORIZED | BOUND | READY | PRESENCE, 5, 5, 4),
            Route::ScreenOnly
        );
    }
    #[test]
    fn admission_and_keepalive_are_rechecked() {
        assert_eq!(rd_receiver_admit(15, 9, 9), 0);
        assert_eq!(rd_receiver_admit(15, 8, 9), 1);
        assert_eq!(rd_receiver_admit(7, 9, 9), 2);
        assert_eq!(rd_receiver_admit(8 | 16, 0, 0), 3);
        assert_eq!(
            rd_receiver_admit(8 | 64 | 128 | 256 | 512 | 1024 | 2048, 0, 0),
            4
        );
        for f in 0..128 {
            let open = f & 15;
            let good = f & 16 != 0;
            let disconnect = f & 32 != 0;
            let keep = good && open & 8 != 0 && !disconnect;
            let read = !disconnect
                && if f & 64 != 0 {
                    open & 2 != 0 || keep
                } else {
                    open != 0 && (good || open & 12 == 0)
                };
            assert_eq!(rd_receiver_next(f), i32::from(read) + 2 * i32::from(keep));
        }
    }
}
