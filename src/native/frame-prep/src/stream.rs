//! Sender state belongs to one authorized stream. The host retains its
//! cancellation tokens and transport handles. Locked pixels are lent only
//! for the duration of a synchronous encode.
#[path = "sender.rs"]
mod sender;
use super::pacing::{Cadence, rd_frame_idle_ms, rd_frame_observe};

const NO_SAMPLE: i64 = -2;
const CONTROL: i64 = -1;
const HEADER: usize = 25;
const MAX_BODY: usize = 4 * 1024 * 1024;
#[repr(C)]
#[derive(Default)]
pub struct Metadata {
    sequence: i64,
    timestamp: i64,
    encode_ms: f64,
    kind: i32,
}

// Framing is identical on the local desktop pipe and the encrypted stream.
// Validate the prefix first, before allocating or waiting for the payload.
#[unsafe(no_mangle)]
pub extern "system" fn rd_stream_length(prefix: &[u8; 4]) -> i32 {
    let bytes = u32::from_be_bytes(*prefix) as usize;
    if !(HEADER..=MAX_BODY).contains(&bytes) {
        return -1;
    }
    (bytes - HEADER) as i32
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_stream_header(bytes: &[u8; HEADER], result: &mut Metadata) -> i32 {
    if !(1..=4).contains(&bytes[0]) {
        return 0;
    }
    *result = Metadata {
        kind: bytes[0] as i32,
        sequence: i64::from_be_bytes(bytes[1..9].try_into().unwrap()),
        timestamp: i64::from_be_bytes(bytes[9..17].try_into().unwrap()),
        encode_ms: f64::from_be_bytes(bytes[17..25].try_into().unwrap()),
    };
    1
}

/// # Safety
/// The caller lends a fresh frame allocation and disjoint, readable payload
/// for one synchronous call. An empty control packet may have a null source.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_stream_write(
    meta: &Metadata,
    payload: *const u8,
    len: i32,
    dst: *mut u8,
    capacity: i32,
) -> i32 {
    if !(1..=4).contains(&meta.kind)
        || !(0..=(MAX_BODY - HEADER) as i32).contains(&len)
        || capacity != len + (HEADER + 4) as i32
        || dst.is_null()
        || (len != 0 && payload.is_null())
    {
        return 0;
    }
    let frame = unsafe { std::slice::from_raw_parts_mut(dst, capacity as usize) };
    write_header(frame, len, meta);
    if len != 0 {
        frame[29..].copy_from_slice(unsafe { std::slice::from_raw_parts(payload, len as usize) });
    }
    1
}

fn write_header(frame: &mut [u8], len: i32, meta: &Metadata) {
    frame[..4].copy_from_slice(&(len + HEADER as i32).to_be_bytes());
    frame[4] = meta.kind as u8;
    frame[5..13].copy_from_slice(&meta.sequence.to_be_bytes());
    frame[13..21].copy_from_slice(&meta.timestamp.to_be_bytes());
    frame[21..29].copy_from_slice(&meta.encode_ms.to_be_bytes());
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_stream_legacy_wait(fps: i32, unchanged: i32, elapsed_ms: f64) -> f64 {
    let rate = fps.clamp(1, 30);
    if unchanged > 0 {
        f64::from(((1000 / rate) * (1 + unchanged.min(5000) / 5)).min(1000))
    } else {
        (1000. / f64::from(rate) - elapsed_ms).max(0.)
    }
}

// Only negotiate representation and pacing. The host independently verifies
// the source pipe and its current generation before allowing another sample.
#[unsafe(no_mangle)]
pub extern "system" fn rd_stream_codec(flags: u32, fps: i32, burst: i32, width: i32) -> u32 {
    const VIDEO: u32 = 1;
    const IDLE: u32 = 2;
    const MOBILE: u32 = 4;
    const SIGNED_OUT: u32 = 8;
    const FOLLOW: u32 = 16;
    const PATCHES: u32 = 32;
    const PAUSE: u32 = 64;
    let live = flags & (IDLE | MOBILE | SIGNED_OUT) == IDLE;
    let interactive = live && fps == 30 && burst == 60;
    let preview = flags & (VIDEO | FOLLOW) == VIDEO | FOLLOW;
    let deferred = preview && flags & SIGNED_OUT != 0;
    let mobile_patches = width == 1280 && flags & (MOBILE | PATCHES | VIDEO) == MOBILE | PATCHES;
    u32::from(live)
        | (u32::from(live && flags & PAUSE != 0) << 1)
        | (u32::from(interactive) << 2)
        | (u32::from(preview) << 3)
        | (u32::from(mobile_patches) << 4)
        | (u32::from(interactive && flags & PATCHES != 0) << 5)
        | (u32::from(deferred) << 6)
        | (u32::from(!deferred && flags & VIDEO != 0) << 7)
}
#[repr(C)]
#[derive(Default)]
pub struct Window {
    frames: [i64; 4],
    len: i32,
}
#[unsafe(no_mangle)]
pub extern "system" fn rd_stream_ack(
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

const FORWARD: i32 = 1;
const SAMPLE: i32 = 2;
const GRANT: i32 = 4;
const RENUMBER: i32 = 8;
#[unsafe(no_mangle)]
pub extern "system" fn rd_stream_forward(
    sequence: i64,
    generation: i64,
    control: i32,
    bytes: i32,
    next: &mut i64,
) -> i32 {
    if sequence == NO_SAMPLE {
        return if generation > 0 && control == 1 && bytes == 0 {
            SAMPLE | GRANT
        } else {
            0
        };
    }
    let mut result = FORWARD;
    if generation > 0 && sequence != CONTROL {
        result |= GRANT;
    }
    if *next >= 0 && sequence >= 0 {
        let Some(n) = next.checked_add(1) else {
            return 0;
        };
        *next = n;
        result |= RENUMBER;
    }
    result
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_stream_preview(w: i32, h: i32, max: i32) -> i32 {
    if w >= 1600 && h > 0 && w % 2 == 0 && h % 2 == 0 && (max <= 0 || w / 2 <= max) {
        w / 2
    } else {
        0
    }
}

// Positive results bound dirty-region area. Zero selects a full frame.
#[unsafe(no_mangle)]
pub extern "system" fn rd_stream_patch(w: i32, h: i32, max: i32, flags: i32) -> i64 {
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

#[repr(C)]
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

#[repr(C)]
#[derive(Default)]
pub struct Wait {
    ms: f64,
    kind: i32,
}
#[unsafe(no_mangle)]
pub extern "system" fn rd_stream_wait(
    state: &mut Schedule,
    wait: &mut Wait,
    event: i32,
    fps: i32,
    flags: u32,
    now: i64,
    work: f64,
    copy: f64,
) {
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
    *wait = Wait::default();
    match event {
        0 => {
            // initialize
            *state = Schedule::default();
            rd_frame_observe(&mut state.cadence, fps, 0.);
        }
        1 => {
            // input invalidates any idle backoff, even before a repaint
            if state.cadence.rate < fps || flags & REGION_INPUT != 0 {
                state.cadence = Cadence::default();
                rd_frame_observe(&mut state.cadence, fps, 0.);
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
            rd_frame_observe(&mut state.cadence, fps, work - copy);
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
                wait.ms = f64::from(rd_frame_idle_ms(state.unchanged, fps, state.cadence.rate));
                state.unchanged = state.unchanged.saturating_add(1);
            }
        }
        4 => state.unchanged = 0,
        _ => wait.kind = -1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stream_wire_bounds_and_mixed_endian_host() {
        let mut frame = [0u8; 32];
        let original = Metadata {
            kind: 4,
            sequence: 123456789,
            timestamp: -12,
            encode_ms: 15.125,
        };
        assert_eq!(
            unsafe { rd_stream_write(&original, b"abc".as_ptr(), 3, frame.as_mut_ptr(), 32) },
            1
        );
        assert_eq!(rd_stream_length(frame[..4].try_into().unwrap()), 3);
        let mut decoded = Metadata::default();
        assert_eq!(
            rd_stream_header(frame[4..29].try_into().unwrap(), &mut decoded),
            1
        );
        assert_eq!(
            (
                decoded.kind,
                decoded.sequence,
                decoded.timestamp,
                decoded.encode_ms
            ),
            (4, 123456789, -12, 15.125)
        );
        assert_eq!(&frame[29..], b"abc");
        assert_eq!(rd_stream_header(&[0; 25], &mut decoded), 0);
        for bytes in [24, u32::MAX, MAX_BODY as u32 + 1] {
            assert_eq!(rd_stream_length(&bytes.to_be_bytes()), -1);
        }
        assert_eq!(rd_stream_length(&25u32.to_be_bytes()), 0);
        assert_eq!(rd_stream_legacy_wait(20, 0, 18.), 32.);
        assert_eq!(rd_stream_legacy_wait(20, 5, 0.), 100.);
    }
    #[test]
    fn only_a_matching_ordered_ack_unblocks_a_generation() {
        let mut a = Window::default();
        for n in 0..4 {
            assert_eq!(rd_stream_ack(&mut a, 4, n, 0, 0), i32::from(n == 3));
        }
        assert_eq!(rd_stream_ack(&mut a, 4, 4, 0, 0), -1);
        assert_eq!(rd_stream_ack(&mut a, 0, 1, 7, 7), -1);
        assert_eq!(rd_stream_ack(&mut a, 0, 0, 7, 6), -1);
        for n in 0..4 {
            assert_eq!(rd_stream_ack(&mut a, 0, n, 7, 7), 1);
        }
        assert_eq!(rd_stream_ack(&mut a, 2, CONTROL, 0, 0), 0);
        assert_eq!(rd_stream_ack(&mut a, 2, NO_SAMPLE, 0, 0), 1);
        assert_eq!(rd_stream_ack(&mut a, 0, CONTROL, 7, 0), 1);
        assert_eq!(rd_stream_ack(&mut a, 0, NO_SAMPLE, 7, 0), -1);
        assert_eq!(rd_stream_ack(&mut a, 0, NO_SAMPLE, 7, 7), 0);
        let mut next = 8;
        assert_eq!(rd_stream_forward(NO_SAMPLE, 7, 1, 1, &mut next), 0);
        assert_eq!(
            rd_stream_forward(NO_SAMPLE, 7, 1, 0, &mut next),
            SAMPLE | GRANT
        );
        assert_eq!(rd_stream_forward(CONTROL, 7, 1, 2, &mut next), FORWARD);
        assert_eq!(
            rd_stream_forward(0, 7, 0, 123, &mut next),
            FORWARD | RENUMBER | GRANT
        );
        assert_eq!(next, 9);
    }
    #[test]
    fn first_frame_and_motion_policy_preserve_coordinates() {
        assert_eq!(
            rd_stream_codec(1 | 2 | 16 | 32 | 64, 30, 60, 1920),
            1 | 2 | 4 | 8 | 32 | 128
        );
        assert_eq!(
            rd_stream_codec(1 | 2 | 8 | 16 | 32 | 64, 30, 60, 1920),
            8 | 64
        );
        assert_eq!(rd_stream_codec(2 | 4 | 32, 30, 60, 1280), 16);
        assert_eq!(rd_stream_codec(2 | 4 | 32, 30, 60, 1920), 0);
        assert_eq!(rd_stream_preview(2560, 1600, 1920), 1280);
        assert_eq!(rd_stream_preview(3840, 2160, 1280), 0);
        assert_eq!(rd_stream_preview(2560, 1599, 1920), 0);
        assert_eq!(rd_stream_patch(1920, 1080, 1920, 3), 0);
        assert_eq!(rd_stream_patch(1920, 1080, 1920, 7), 32400);
        assert_eq!(rd_stream_patch(1920, 1080, 1920, 15), 518400);
    }
    #[test]
    fn input_resets_a_stalled_encoder_and_retries_before_backoff() {
        let mut s = Schedule::default();
        let mut w = Wait::default();
        rd_stream_wait(&mut s, &mut w, 0, 30, 0, 100, 0., 0.);
        rd_stream_wait(&mut s, &mut w, 2, 30, WAKE, 100, 800., 0.);
        assert_eq!((s.cadence.rate, w.kind), (1, INTERRUPT));
        rd_stream_wait(&mut s, &mut w, 1, 30, BURST, 100, 0., 0.);
        assert_eq!((s.cadence.rate, s.interactive_until), (30, 250));
        for expected in [RETRY, RETRY, IDLE] {
            rd_stream_wait(&mut s, &mut w, 3, 30, BURST, 100, 0., 0.);
            assert_eq!(w.kind, expected);
        }
    }
}
