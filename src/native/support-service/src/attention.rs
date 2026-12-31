//! Policy gate for the existing verified broker's secure-attention handler.
//! The caller owns the live pipe and Windows impersonation scope.
use std::sync::Mutex;

static SERIAL: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, PartialEq, Debug)]
#[repr(i32)]
enum Step {
    Read = 1,
    Begin,
    Send,
    Restore,
}
use Step::*;
const ABSENT: i32 = -1;

fn request(mut apply: impl FnMut(Step) -> i32) -> bool {
    match apply(Read) {
        1 | 3 => apply(Send) == 1,
        ABSENT => {
            if apply(Begin) != 1 {
                return false;
            }
            let sent = apply(Read) == 1 && apply(Send) == 1;
            // Always release the transient setting, including callback errors.
            apply(Restore) == 1 && sent
        }
        _ => false,
    }
}

#[unsafe(no_mangle)]
extern "system" fn rd_attention_request(system: i32, apply: extern "system" fn(i32) -> i32) -> i32 {
    if system != 1 {
        return 0;
    }
    let Ok(_guard) = SERIAL.lock() else {
        return 0;
    };
    i32::from(request(|step| apply(step as i32)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn denied_or_changed_policy_never_dispatches_and_cleanup_runs_on_failure() {
        for policy in [0, 2, 4, -2] {
            assert!(!request(|step| {
                assert_eq!(step, Read);
                policy
            }));
        }
        for policy in [1, 3] {
            assert!(request(|step| match step {
                Read => policy,
                Send => 1,
                _ => unreachable!(),
            }));
        }
        for policy in [1, 2] {
            let mut steps = Vec::new();
            assert!(!request(|step| {
                steps.push(step);
                match step {
                    Read if steps.len() == 1 => ABSENT,
                    Read => policy,
                    Send => 0,
                    _ => 1,
                }
            }));
            assert_eq!(steps.last(), Some(&Restore));
            assert_eq!(steps.contains(&Send), policy == 1);
        }
    }
}
