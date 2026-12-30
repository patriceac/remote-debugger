//! Shared by the native viewer and the installed host's video bridge.
use serde_json::{Value, json};

pub struct Viewing {
    pub windows: bool,
    pub follow: bool,
    pub interactive: bool,
    pub seconds: u32,
    pub args: Value,
}

pub struct Options {
    pub android: bool,
    pub follow: bool,
    pub pause: bool,
    pub economy: bool,
    pub h264: bool,
    pub fps: u32,
    pub monitor: i32,
    pub seconds: u32,
}

impl Options {
    pub fn negotiate(self, route: &str) -> Viewing {
        let windows = !self.android && matches!(route, "Direct LAN" | "Direct WAN" | "Relay");
        let follow = windows && self.follow && self.pause;
        let economy = self.economy && route == "Relay";
        let fps = self.fps.clamp(1, if economy { 3 } else { 30 });
        let interactive = fps == 30 && (windows || route == "Direct WAN");
        Viewing {
            windows,
            follow,
            interactive,
            seconds: self.seconds.clamp(1, if windows { 12 * 3600 } else { 300 }),
            args: json!({
                "codec":"auto", "h264":self.h264, "fps":fps, "monitor":self.monitor,
                "followDesktop":follow, "retryDesktopStart":follow, "serviceVideo":follow,
                "transitionVideo":follow, "desktopPause":windows && self.pause,
                "interactiveFps":if interactive {60}else{0},
                "maxWidth":if economy {1280}else{1920}, "quality":if economy {55}else{65},
                "relayEconomy":economy, "streamIdle":windows, "jpegRegions":windows && interactive,
            }),
        }
    }
}

pub fn ack_before_decode(windows: bool, route: &str, kind: u8) -> bool {
    if windows {
        matches!(route, "Direct LAN" | "Direct WAN" | "Relay") && matches!(kind, 1 | 2)
    } else {
        route == "Direct WAN" && kind == 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_live_windows_viewer_can_follow_a_desktop_change() {
        let plan = |android, pause, route| {
            Options {
                android,
                follow: true,
                pause,
                economy: true,
                h264: true,
                fps: 60,
                monitor: -1,
                seconds: 86400,
            }
            .negotiate(route)
        };
        let local = plan(false, true, "Direct LAN");
        assert!(local.windows && local.follow && local.interactive);
        assert_eq!(local.seconds, 43200);
        assert_eq!(local.args["jpegRegions"], true);
        assert_eq!(local.args["fps"], 30);
        assert!(!plan(false, false, "Direct LAN").follow);
        let relay = plan(false, true, "Relay");
        assert!(relay.follow && !relay.interactive);
        assert_eq!(relay.args["fps"], 3);
        let phone = plan(true, true, "Direct WAN");
        assert!(!phone.windows && !phone.follow && phone.interactive);
        assert_eq!(phone.seconds, 300);
        assert_eq!(phone.args["jpegRegions"], false);
        assert!(!ack_before_decode(true, "unknown", 1));
    }
}
