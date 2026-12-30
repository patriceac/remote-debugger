//! Classify each request independently. An operation describes the handler,
//! never the permissions of the caller or the currently attached desktop.

#[derive(Debug, PartialEq, Eq)]
#[repr(i32)]
enum Handler {
    Invalid,
    Lock,
    Maintenance,
    Status,
    Refresh,
    Heartbeat,
    Disconnect,
    Resume,
    End,
    UpdateOpen,
    UpdateTransfer,
    Candidates,
    EnsureCurrent,
    Power,
    InputOpen,
    Input,
    Transfer,
    Stream,
    Cancel,
    Command,
    Unsupported,
    Direct,
    Cached,
}

const DESKTOP: u32 = 1;
const USER: u32 = 2;
const OWNER: u32 = 4;
const UPDATE: u32 = 8;
const SIGN_IN: u32 = 16;
const RESTART: u32 = 32;
const PRESENCE: u32 = 64;
const LOCK_SCREEN: u32 = 128;

fn classify(op: &str) -> (Handler, u32) {
    use Handler::*;
    // Keep each exact operation in one group. In particular, changing the
    // retry behavior of an operation must not grant access to another desktop.
    let (handler, mut scope) = match op {
        "screen.lock" => (Lock, 0),
        "maintenance.status" => (Maintenance, 0),
        "status" => (Status, USER),
        "screen.refresh" => (Refresh, DESKTOP),
        "session.heartbeat" => (Heartbeat, OWNER | UPDATE),
        "session.disconnect" => (Disconnect, OWNER | UPDATE),
        "update.resume" => (Resume, UPDATE),
        "session.end" | "revoke" => (End, OWNER),
        "update.open" => (UpdateOpen, UPDATE),
        "update.transfer" => (UpdateTransfer, UPDATE),
        "connection.candidates" => (Candidates, OWNER),
        "platform.ensureCurrent" => (EnsureCurrent, UPDATE),
        "ui.input.open" => (InputOpen, 0),
        "ui.input" => (Input, DESKTOP),
        "file.upload" | "file.download" => (Transfer, USER),
        "screen.stream" => (Stream, DESKTOP),
        "cancel" => (Cancel, USER),
        "command" => (Command, USER),
        "maintenance.session" | "maintenance.elevated" => (Unsupported, 0),
        "power.resume" | "power.preflight" | "power.cancelWait" => (Power, RESTART),
        _ if op.starts_with("power.") => (Power, 0),
        "screenshot" | "monitors" => (Direct, DESKTOP),
        "clipboard.begin" | "clipboard.read" | "clipboard.write" | "wake.info" => (Direct, 0),
        "shell.dropTarget"
        | "shell.selection"
        | "shell.positionDesktop"
        | "files.manifest"
        | "files.conflicts"
        | "files.createDirectories"
        | "upload.begin"
        | "file.info"
        | "file.read"
        | "files"
        | "processes"
        | "process.info"
        | "system"
        | "network"
        | "services"
        | "events"
        | "history"
        | "windows"
        | "ui.inspect"
        | "upload.chunk"
        | "upload.status" => (Direct, USER),
        "ui.click" | "ui.key" | "ui.text" | "ui.mouse" | "debug.attach" | "debug.dump"
        | "start" | "stop" | "restart" | "upload.commit" | "upload.abort" => (Cached, USER),
        "update.snapshot"
        | "update.challenge"
        | "update.begin"
        | "update.status"
        | "update.chunk"
        | "update.chunk.binary"
        | "update.stage"
        | "update.commit"
        | "update.health"
        | "update.confirm"
        | "update.cancel"
        | "update.release" => (Cached, UPDATE),
        "admin.inspect"
        | "admin.checkNow"
        | "pair.v2"
        | "maintenance.verifyRD"
        | "maintenance.repairRD" => (Cached, PRESENCE),
        _ => (Cached, 0),
    };
    if scope & UPDATE != 0 {
        scope |= SIGN_IN;
    }
    if scope & DESKTOP != 0 || matches!(handler, InputOpen | Status | Maintenance) {
        scope |= LOCK_SCREEN;
    }
    if scope & (LOCK_SCREEN | OWNER) != 0 {
        scope |= SIGN_IN | RESTART | PRESENCE;
    }
    (handler, scope)
}

/// # Safety
/// The caller pins the UTF-16 operation until return and supplies a distinct output slot.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_receiver_operation(
    name: *const u16,
    len: i32,
    scope: &mut u32,
) -> i32 {
    *scope = 0;
    let mut buf = [0; 128];
    let Some(op) = (unsafe { super::channel::operation(name, len, &mut buf) }) else {
        return Handler::Invalid as i32;
    };
    let (handler, flags) = classify(op);
    *scope = flags;
    handler as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scopes_do_not_cross_desktop_or_restart_boundaries() {
        assert_eq!(
            classify("session.heartbeat").1,
            OWNER | UPDATE | SIGN_IN | RESTART | PRESENCE
        );
        assert_eq!(classify("update.snapshot").1, UPDATE | SIGN_IN);
        assert_eq!(classify("power.resume").1, RESTART);
        assert_eq!(classify("command"), (Handler::Command, USER));
        assert_eq!(classify("ui.input.open").1 & DESKTOP, 0);
        assert_eq!(
            classify("screen.stream").1,
            DESKTOP | LOCK_SCREEN | SIGN_IN | RESTART | PRESENCE
        );
        assert_eq!(classify("upload.commit"), (Handler::Cached, USER));
        assert_eq!(classify("upload.status"), (Handler::Direct, USER));
        assert_eq!(classify("unknown"), (Handler::Cached, 0));
    }
}
