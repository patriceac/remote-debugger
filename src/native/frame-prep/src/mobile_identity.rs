//! Permitted operations for a verified, unexpired mobile delegation.
pub(super) fn allows(operation: &str) -> bool {
    matches!(
        operation,
        "pair.v2"
            | "connection.candidates"
            | "session.heartbeat"
            | "session.disconnect"
            | "session.end"
            | "status"
            | "system"
            | "processes"
            | "process.info"
            | "network"
            | "services"
            | "events"
            | "history"
            | "monitors"
            | "screen.stream"
            | "screen.refresh"
            | "screen.lock"
            | "screenshot"
            | "ui.input.open"
            | "ui.input"
            | "ui.key"
            | "files"
            | "files.manifest"
            | "files.createDirectories"
            | "file.info"
            | "file.upload"
            | "file.download"
            | "upload.begin"
            | "upload.abort"
            | "clipboard.begin"
            | "clipboard.read"
            | "clipboard.write"
            | "wake.info"
            | "wake"
            | "cancel"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn phone_is_support_only() {
        for op in ["files.manifest", "screen.stream", "session.end"] {
            assert!(allows(op));
        }
        for op in [
            "admin.inspect",
            "setup.network",
            "update.begin",
            "shell.selection",
            "ui.input\0",
        ] {
            assert!(!allows(op));
        }
    }
}
