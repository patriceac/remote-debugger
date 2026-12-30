//! Desktop-video handoff state. One instance per authenticated stream.
//! No handles, grants or pictures are retained here. The host checks the
//! active Windows desktop, consent and pipe identity at each I/O boundary.

#[derive(Default)]
#[repr(C)]
pub struct Handoff {
    lost: i64,
    idle_at: i64,
    last_sample: i64,
    session: i32,
    from_sign_in: i32,
    started: i32,
    progress: i32,
}

const OPEN: i32 = 0;
const LOSS: i32 = 1;
const PREVIEW: i32 = 2;
const SENT: i32 = 3;
const GAP: i32 = 4;
const SWITCHING: i32 = 256;
const IDLE: i32 = 512;
const WAKE_ON_RETIRE: i32 = 1024;

#[unsafe(no_mangle)]
pub extern "system" fn rd_video_handoff(
    video: &mut Handoff,
    event: i32,
    now: i64,
    tick: i64,
    flags: i32,
) -> i32 {
    match event {
        OPEN => {
            // Only a transient failure before the first network write can
            // retry this negotiation. Never restart the viewer's ACK window.
            if flags & 1 == 0 {
                return if flags & 2 != 0 { -1 } else { -2 };
            }
            if flags & 4 == 0 {
                return -2;
            }
            let first = video.started == 0;
            video.progress = 0;
            video.started = 1;
            i32::from(first)
        }
        LOSS => {
            video.lost = now;
            video.session = tick as i32;
            video.from_sign_in = flags;
            video.last_sample = 0;
            video.idle_at = now.saturating_add(1000);
            0
        }
        PREVIEW => {
            // Only confirmed Windows progress on the outgoing console may be
            // held across a gap. A replacement login screen is always live only.
            let progress = if flags & 1 != 0 {
                1
            } else if flags & 2 != 0 {
                2
            } else if video.from_sign_in != 0 {
                3
            } else {
                1
            };
            if video.progress == progress {
                return 0;
            }
            if video.progress != 0 {
                return -1;
            }
            video.progress = progress;
            progress
        }
        SENT => {
            video.last_sample = now;
            0
        }
        GAP => {
            let initial =
                video.lost > 0 && tick.saturating_sub(video.lost) < 350 && video.last_sample == 0;
            let pulled = flags & 1 != 0;
            let mut action = 0;
            if !pulled && video.progress != 0 {
                video.progress = 0;
                action |= SWITCHING;
                video.idle_at = now.saturating_add(1000);
            }
            if video.started != 0 && now >= video.idle_at {
                if !pulled
                    || video.last_sample == 0
                    || tick.saturating_sub(video.last_sample) >= 900
                {
                    action |= IDLE;
                }
                video.idle_at = now.saturating_add(1000);
            }
            if initial && flags & 2 != 0 {
                action |= WAKE_ON_RETIRE;
            }
            let delay = if pulled {
                let interval = if initial { 8 } else { 33 };
                (interval - now.saturating_sub(tick).max(0)).max(0) as i32
            } else if initial {
                8
            } else {
                25
            };
            action | delay
        }
        _ => -1,
    }
}

// Input facts are scoped to one verified broker and one active read. The
// runtime keeps the exact process, pipe and Windows event IDs on its side.
#[unsafe(no_mangle)]
pub extern "system" fn rd_video_window(
    rule: i32,
    a: i64,
    b: i64,
    c: i64,
    d: i64,
    flags: i32,
) -> i32 {
    let allowed = match rule {
        // Session ID, observed session, event tick, age of loss. The host
        // validates the GUID and OS event freshness before supplying it.
        0 => a > 0 && a == b && c >= -1500 && (0..12000).contains(&d) && flags == 1,
        // Both event and old desktop must name the same session.
        1 => a > 0 && b > 0 && a == c && (a == b || flags == 1),
        // Positive shutdown signal in the same leased console.
        2 => a > 0 && a == b && (0..12000).contains(&c) && d > 0 && flags == 1,
        3 => (0..500).contains(&a),
        // A pre-generation controller may use only the very first desktop.
        4 => b > 0 && (a == b || a == 0 && b == c),
        // A registered process can bind an empty generation once.
        5 => a == b && flags == 1,
        // A stale native read may retire only into the same transition,
        // and a second replacement must wait until the first has drained.
        6 => a >= 1500 && flags == 1,
        _ => false,
    };
    i32::from(allowed)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_stream_across_sources_and_only_verified_progress_can_persist() {
        let mut v = Handoff::default();
        assert_eq!(rd_video_handoff(&mut v, OPEN, 0, 0, 2), -1);
        assert_eq!(rd_video_handoff(&mut v, OPEN, 0, 0, 1), -2);
        assert_eq!(rd_video_handoff(&mut v, OPEN, 0, 0, 5), 1);
        rd_video_handoff(&mut v, LOSS, 1000, 3, 0);
        assert_eq!(
            rd_video_handoff(&mut v, GAP, 1010, 1010, 2),
            8 | WAKE_ON_RETIRE
        );
        assert_eq!(rd_video_handoff(&mut v, GAP, 1015, 1010, 1), 3);
        assert_eq!(rd_video_handoff(&mut v, PREVIEW, 0, 0, 2), 2);
        rd_video_handoff(&mut v, SENT, 1030, 0, 0);
        assert_eq!(rd_video_handoff(&mut v, GAP, 1031, 1030, 1), 32);
        assert_eq!(rd_video_handoff(&mut v, PREVIEW, 0, 0, 1), -1);
        assert_eq!(rd_video_handoff(&mut v, GAP, 1060, 1060, 0), 25 | SWITCHING);
        assert_eq!(rd_video_handoff(&mut v, PREVIEW, 0, 0, 1), 1);
        assert_eq!(rd_video_handoff(&mut v, OPEN, 0, 0, 5), 0);
        rd_video_handoff(&mut v, LOSS, 2000, 4, 1);
        assert_eq!(rd_video_handoff(&mut v, PREVIEW, 0, 0, 0), 3);
        assert_eq!(rd_video_handoff(&mut v, GAP, 3010, 3010, 1), 33 | IDLE);
    }

    #[test]
    fn stale_samples_rebinds_and_cross_console_changes_are_bounded() {
        assert_eq!(rd_video_window(0, 3, 3, -1500, 11_999, 1), 1);
        assert_eq!(rd_video_window(0, 3, 3, -1501, 11_999, 1), 0);
        assert_eq!(rd_video_window(1, 3, 4, 3, 0, 0), 0);
        assert_eq!(rd_video_window(1, 3, 4, 3, 0, 1), 1);
        assert_eq!(rd_video_window(2, 3, 3, 100, 0, 1), 0);
        assert_eq!(rd_video_window(2, 3, 3, 12_000, 1, 1), 0);
        assert_eq!(rd_video_window(3, 500, 0, 0, 0, 0), 0);
        assert_eq!(rd_video_window(4, 0, 4, 3, 0, 0), 0);
        assert_eq!(rd_video_window(5, 4, 4, 0, 0, 1), 1);
        assert_eq!(rd_video_window(6, 1499, 0, 0, 0, 1), 0);
        assert_eq!(rd_video_window(6, 1500, 0, 0, 0, 1), 1);
        assert_eq!(rd_video_window(6, 1500, 0, 0, 0, 0), 0);
    }
}
