//! Exact names route authenticated requests and delimit what may be recorded
//! in history. Unknown names can contain arbitrary input and are never logged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Handler {
    Pair,
    Admin,
    Status,
    Refresh,
    Lock,
    Restart,
    Heartbeat,
    Disconnect,
    Cancel,
    End,
    Candidates,
    InputOpen,
    Input,
    Stream,
    Monitors,
    Screenshot,
    Clipboard,
    Files,
    Confirm,
    Maintenance,
    Diagnostics,
    Unsupported,
}

impl Handler {
    pub(super) fn screen_scope(self) -> bool {
        matches!(
            self,
            Self::Status
                | Self::Refresh
                | Self::Lock
                | Self::Heartbeat
                | Self::Disconnect
                | Self::End
                | Self::Candidates
                | Self::InputOpen
                | Self::Input
                | Self::Stream
                | Self::Monitors
                | Self::Screenshot
        )
    }
}

pub(super) fn classify(op: &str) -> Handler {
    use Handler::*;
    match op {
        "pair.v2" => Pair,
        "admin.inspect" | "admin.checkNow" => Admin,
        "status" => Status,
        "screen.refresh" => Refresh,
        "screen.lock" => Lock,
        "power.preflight" | "power.restartConfirmed" => Restart,
        "session.heartbeat" => Heartbeat,
        "session.disconnect" => Disconnect,
        "cancel" => Cancel,
        "session.end" | "revoke" => End,
        "connection.candidates" => Candidates,
        "ui.input.open" => InputOpen,
        "ui.input" => Input,
        "screen.stream" => Stream,
        "screenshot" => Screenshot,
        "monitors" => Monitors,
        "clipboard.begin" | "clipboard.read" | "clipboard.write" => Clipboard,
        "shell.dropTarget"
        | "shell.selection"
        | "shell.positionDesktop"
        | "files.manifest"
        | "files.conflicts"
        | "files.createDirectories"
        | "upload.begin"
        | "upload.chunk"
        | "upload.status"
        | "upload.commit"
        | "upload.abort"
        | "file.info"
        | "file.read"
        | "files"
        | "file.upload"
        | "file.download" => Files,
        "update.confirm" | "platform.ensureCurrent" => Confirm,
        "maintenance.status" | "update.status" | "update.snapshot" | "maintenance.verifyRD" => {
            Maintenance
        }
        "wake.info" | "system" | "processes" | "process.info" | "network" | "services"
        | "events" | "windows" | "history" | "ui.inspect" => Diagnostics,
        _ => Unsupported,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn screen_permission_is_never_an_account_or_update_permission() {
        for op in ["monitors", "ui.input", "session.end", "session.heartbeat", "screen.lock"] {
            assert!(classify(op).screen_scope());
        }
        for op in [
            "power.preflight",
            "power.restartConfirmed",
            "file.upload",
            "clipboard.begin",
            "admin.inspect",
            "cancel",
            "update.confirm",
            "update.status",
            "system",
            "shell.dropTarget",
            "unknown",
            "ui.input.extra",
        ] {
            assert!(!classify(op).screen_scope());
        }
        assert_eq!(classify("update.status"), Handler::Maintenance);
        assert_eq!(classify("update.stage"), Handler::Unsupported);
    }
}
