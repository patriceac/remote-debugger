//! Sender state belongs to one authorized stream. The host retains its
//! cancellation tokens and transport handles. Locked pixels are lent only
//! for the duration of a synchronous encode.
#[path = "sender.rs"]
pub(crate) mod sender;
use super::pacing::{Cadence, idle_ms, observe_work};

const NO_SAMPLE: i64 = -2;
const CONTROL: i64 = -1;
const HEADER: usize = 25;
const MAX_BODY: usize = 4 * 1024 * 1024;
#[derive(Default)]
pub struct Metadata {
    sequence: i64,
    timestamp: i64,
    encode_ms: f64,
    kind: i32,
}

fn write_header(frame: &mut [u8], len: i32, meta: &Metadata) {
    frame[..4].copy_from_slice(&(len + HEADER as i32).to_be_bytes());
    frame[4] = meta.kind as u8;
    frame[5..13].copy_from_slice(&meta.sequence.to_be_bytes());
    frame[13..21].copy_from_slice(&meta.timestamp.to_be_bytes());
    frame[21..29].copy_from_slice(&meta.encode_ms.to_be_bytes());
}

pub(crate) fn control(data: &serde_json::Value, timestamp: i64) -> std::io::Result<Vec<u8>> {
    let payload = serde_json::to_vec(data)?;
    if payload.len() > MAX_BODY - HEADER {
        return Err(std::io::ErrorKind::FileTooLarge.into());
    }
    let mut packet = vec![0; 4 + HEADER];
    write_header(
        &mut packet,
        payload.len() as i32,
        &Metadata {
            sequence: CONTROL,
            timestamp,
            kind: 3,
            ..Default::default()
        },
    );
    packet.extend_from_slice(&payload);
    Ok(packet)
}

#[derive(Default)]
pub struct Window {
    frames: [i64; 4],
    len: i32,
}
impl Window {
    pub(crate) fn pending(&self) -> bool {
        self.len > 0
    }
}
pub(crate) fn ack(
    window: &mut Window,
    limit: i32,
    sequence: i64,
    generation: i64,
    received: i64,
) -> i32 {
    if !(0..=4).contains(&window.len) {
        return -1;
    }
    let n = window.len as usize;
    if limit != 0 {
        if !matches!(limit, 2 | 4) || window.len >= limit {
            return -1;
        }
        window.frames[n] = sequence;
        window.len += 1;
        return i32::from(window.len == limit);
    }
    if n == 0
        || sequence != window.frames[0]
        || (generation > 0 && sequence != CONTROL && received != generation)
    {
        return -1;
    }
    window.frames.copy_within(1..n, 0);
    window.len -= 1;
    i32::from(sequence != NO_SAMPLE)
}

// Positive results bound dirty-region area. Zero selects a full frame.
fn patch_limit(w: i32, h: i32, max: i32, flags: i32) -> i64 {
    const ENABLED: i32 = 1;
    const VIDEO: i32 = 2;
    const GPU: i32 = 4;
    const INPUT: i32 = 8;
    if flags & ENABLED == 0 || w <= 0 || w > max || !(1..=65535).contains(&h) {
        return 0;
    }
    let area = i64::from(w) * i64::from(h);
    if flags & VIDEO == 0 {
        return area;
    }
    if flags & GPU == 0 {
        return 0;
    }
    area / if flags & INPUT != 0 { 4 } else { 64 }
}

#[derive(Default)]
pub struct Schedule {
    cadence: Cadence,
    interactive_until: i64,
    retries: i32,
    unchanged: i32,
}
const GPU: u32 = 1;
const BURST: u32 = 2;
const REGION_INPUT: u32 = 4;
const WAKE: u32 = 8;
const DELAY: i32 = 0;
const INTERRUPT: i32 = 1;
const IDLE: i32 = 2;
const RETRY: i32 = 3;

#[derive(Default)]
pub struct Wait {
    pub(crate) ms: f64,
    kind: i32,
}
pub(crate) fn wait(
    state: &mut Schedule,
    event: i32,
    fps: i32,
    flags: u32,
    now: i64,
    work: f64,
    copy: f64,
) -> Wait {
    let burst = flags & BURST != 0;
    let gpu = flags & GPU != 0;
    let delay = |cadence: &Cadence, active: bool| {
        let interval = if active {
            cadence.interactive_ms
        } else {
            cadence.interval_ms
        };
        (interval - work).max(0.)
    };
    let mut wait = Wait::default();
    match event {
        0 => {
            // initialize
            *state = Schedule::default();
            observe_work(&mut state.cadence, fps, 0.);
        }
        1 => {
            // input invalidates any idle backoff, even before a repaint
            if state.cadence.rate < fps || flags & REGION_INPUT != 0 {
                state.cadence = Cadence::default();
                observe_work(&mut state.cadence, fps, 0.);
            }
            state.unchanged = 0;
            state.retries = if gpu { 4 } else { 2 };
            if burst {
                state.interactive_until = now.saturating_add(150);
            }
            wait.ms = delay(&state.cadence, burst);
        }
        2 => {
            // issued a frame
            state.unchanged = 0;
            state.retries = 0;
            observe_work(&mut state.cadence, fps, work - copy);
            wait.ms = delay(&state.cadence, burst && now < state.interactive_until);
            wait.kind =
                if (burst || state.cadence.rate < fps) && (wait.ms > 0. || flags & WAKE != 0) {
                    INTERRUPT
                } else {
                    DELAY
                };
        }
        3 => {
            // no sample or unchanged region
            if state.retries > 0 {
                state.retries -= 1;
                wait.kind = RETRY;
                wait.ms = if gpu { 0. } else { 8. };
            } else {
                wait.kind = IDLE;
                wait.ms = f64::from(idle_ms(state.unchanged, fps, state.cadence.rate));
                state.unchanged = state.unchanged.saturating_add(1);
            }
        }
        4 => state.unchanged = 0,
        _ => wait.kind = -1,
    }
    wait
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stream_wire_bounds_and_mixed_endian_host() {
        let mut frame = [0u8; 32];
        let meta = Metadata {
            kind: 4,
            sequence: 123456789,
            timestamp: -12,
            encode_ms: 15.125,
        };
        write_header(&mut frame, 3, &meta);
        assert_eq!(&frame[..4], &28i32.to_be_bytes());
        assert_eq!(frame[4], 4);
        assert_eq!(&frame[5..13], &meta.sequence.to_be_bytes());
        assert_eq!(&frame[13..21], &meta.timestamp.to_be_bytes());
        assert_eq!(&frame[21..29], &meta.encode_ms.to_be_bytes());
    }
    #[test]
    fn only_a_matching_ordered_ack_unblocks_a_generation() {
        let mut a = Window::default();
        for n in 0..4 {
            assert_eq!(ack(&mut a, 4, n, 0, 0), i32::from(n == 3));
        }
        assert_eq!(ack(&mut a, 4, 4, 0, 0), -1);
        assert_eq!(ack(&mut a, 0, 1, 7, 7), -1);
        assert_eq!(ack(&mut a, 0, 0, 7, 6), -1);
        for n in 0..4 {
            assert_eq!(ack(&mut a, 0, n, 7, 7), 1);
        }
        assert_eq!(ack(&mut a, 2, CONTROL, 0, 0), 0);
        assert_eq!(ack(&mut a, 2, NO_SAMPLE, 0, 0), 1);
        assert_eq!(ack(&mut a, 0, CONTROL, 7, 0), 1);
        assert_eq!(ack(&mut a, 0, NO_SAMPLE, 7, 0), -1);
        assert_eq!(ack(&mut a, 0, NO_SAMPLE, 7, 7), 0);
    }
    #[test]
    fn first_frame_and_motion_policy_preserve_coordinates() {
        assert_eq!(patch_limit(1920, 1080, 1920, 3), 0);
        assert_eq!(patch_limit(1920, 1080, 1920, 7), 32400);
        assert_eq!(patch_limit(1920, 1080, 1920, 15), 518400);
    }
    #[test]
    fn input_resets_a_stalled_encoder_and_retries_before_backoff() {
        let mut s = Schedule::default();
        wait(&mut s, 0, 30, 0, 100, 0., 0.);
        let w = wait(&mut s, 2, 30, WAKE, 100, 800., 0.);
        assert_eq!((s.cadence.rate, w.kind), (1, INTERRUPT));
        wait(&mut s, 1, 30, BURST, 100, 0., 0.);
        assert_eq!((s.cadence.rate, s.interactive_until), (30, 250));
        for expected in [RETRY, RETRY, IDLE] {
            let w = wait(&mut s, 3, 30, BURST, 100, 0., 0.);
            assert_eq!(w.kind, expected);
        }
    }
}
