//! One policy per capture buffer. Only called for an eligible user monitor.
//! A negative result selects GDI, otherwise it is the GPU repaint wait in ms.

#[repr(C)]
#[derive(Default)]
pub struct Source {
    next_ms: i64,
    retries: i32,
    defer: i32,
}

const GDI: i32 = -1;
const OPEN: i32 = 0;
const ACTIVE: i32 = 1;
const FAILED: i32 = 2;

#[unsafe(no_mangle)]
pub extern "system" fn rd_frame_source(
    state: &mut Source,
    now_ms: i64,
    event: i32,
    repaint: i32,
) -> i32 {
    match event {
        FAILED => {
            // The outgoing relay may still own duplication. Back off while GDI
            // keeps delivering frames, then retire this output until reset.
            if state.retries < 2 {
                state.retries += 1;
                state.next_ms = now_ms.saturating_add(2000 * i64::from(state.retries));
            }
            return GDI;
        }
        OPEN if state.defer != 0 => {
            state.defer = 0;
            return GDI;
        }
        OPEN if now_ms >= state.next_ms => {
            // Unsupported or rotated output returns no handle and no error.
            // Only a reported failure should arm another attempt.
            state.next_ms = i64::MAX;
        }
        ACTIVE => {}
        _ => return GDI,
    }
    if repaint != 0 { 16 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_delivers_gdi_first_and_unsupported_output_stays_on_gdi() {
        let mut state = Source {
            defer: 1,
            ..Source::default()
        };
        assert_eq!(rd_frame_source(&mut state, 0, OPEN, 1), GDI);
        assert_eq!(rd_frame_source(&mut state, 1, OPEN, 1), 16);
        assert_eq!(rd_frame_source(&mut state, 5000, OPEN, 0), GDI);
    }

    #[test]
    fn duplication_failures_back_off_twice_per_desktop() {
        let mut state = Source::default();
        assert_eq!(rd_frame_source(&mut state, 0, OPEN, 0), 0);
        assert_eq!(rd_frame_source(&mut state, 1, ACTIVE, 1), 16);
        for (error, retry) in [(50, 2050), (2100, 6100)] {
            assert_eq!(rd_frame_source(&mut state, error, FAILED, 0), GDI);
            assert_eq!(rd_frame_source(&mut state, retry - 1, OPEN, 0), GDI);
            assert_eq!(rd_frame_source(&mut state, retry, OPEN, 0), 0);
        }
        assert_eq!(rd_frame_source(&mut state, 6200, FAILED, 0), GDI);
        assert_eq!(rd_frame_source(&mut state, 90_000, OPEN, 0), GDI);
    }
}
