//! Both the standby receiver and desktop must bind consent to the same
//! private network and receiver. Keep the original relay URL verbatim.
use sha2::{Digest, Sha256};

pub(super) fn scope(relay: &str, security: &str, group: &str, device: &str) -> String {
    let value = format!("{relay}/{security}/{group}/{device}");
    format!("{:X}", Sha256::digest(value))
}
