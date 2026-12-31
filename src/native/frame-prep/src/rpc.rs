//! Windows RPC framing, channel leases and persistent reply correlation.
//! The caller holds a lock on the pool while moving its matching stream handles.
const MAX: u32 = 4 * 1024 * 1024;
const TTL: u64 = 20_000;

#[repr(C)]
#[derive(Default)]
pub struct Pool {
    generation: u64,
    deadline: [u64; 4],
    order: [u32; 4],
    count: u32,
}

impl Pool {
    // Dequeue before use. A checked out connection is never shared with a
    // concurrent request, and invalidating the pool fences all older leases.
    fn take(&mut self, now: u64, matches: u32) -> i32 {
        if self.count == 0 {
            return -1;
        }
        let slot = self.order[0] as usize;
        self.order.rotate_left(1);
        self.count -= 1;
        let deadline = std::mem::take(&mut self.deadline[slot]);
        let reuse = now < deadline && matches & (1 << slot) != 0;
        slot as i32 + if reuse { 0 } else { 4 }
    }
    fn put(&mut self, epoch: u64, capacity: u32, now: u64) -> i32 {
        if epoch != self.generation || self.count >= capacity.min(4) {
            return -1;
        }
        let Some(slot) = self.deadline.iter().position(|&s| s == 0) else {
            return -1;
        };
        self.deadline[slot] = now.saturating_add(TTL);
        self.order[self.count as usize] = slot as u32;
        self.count += 1;
        slot as i32
    }
    fn clear(&mut self) {
        *self = Self {
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_rpc_lease(
    pool: &mut Pool,
    op: i32,
    now: u64,
    epoch: u64,
    info: u32,
) -> i32 {
    if pool.count > 4 || pool.order.iter().any(|&slot| slot >= 4) {
        return -2;
    }
    match op {
        0 => pool.take(now, info),
        1 => pool.put(epoch, info, now),
        2 => {
            pool.clear();
            0
        }
        _ => -2,
    }
}

/// # Safety
/// For a received header the caller lends exactly four bytes. For a send,
/// the output has four extra bytes and does not overlap the input.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_rpc_frame(input: *const u8, len: u32, output: *mut u8) -> i32 {
    if input.is_null() || !(1..=MAX).contains(&len) {
        return -1;
    }
    if output.is_null() {
        if len != 4 {
            return -1;
        }
        let size = u32::from_be_bytes(unsafe { input.cast::<[u8; 4]>().read() });
        return if (1..=MAX).contains(&size) {
            size as i32
        } else {
            -1
        };
    }
    unsafe {
        output.cast::<[u8; 4]>().write(len.to_be_bytes());
        std::ptr::copy_nonoverlapping(input, output.add(4), len as usize);
    }
    len as i32 + 4
}

/// # Safety
/// Both request IDs are borrowed UTF-16 strings for this call only.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_rpc_reply(
    expected: *const u16,
    actual: *const u16,
    len: i32,
    got: i32,
    keep: i32,
) -> i32 {
    if expected.is_null() || actual.is_null() || len != got || !(0..=MAX as i32).contains(&len) {
        return -1;
    }
    let id = |p| unsafe { std::slice::from_raw_parts(p, len as usize) };
    if id(expected) != id(actual) {
        -1
    } else {
        i32::from(keep != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn idle_leases_are_exclusive_scoped_and_fenced_by_clear() {
        let mut pool = Pool::default();
        assert_eq!(pool.put(0, 1, 100), 0);
        assert_eq!(pool.put(0, 1, 101), -1);
        assert_eq!(pool.take(102, 0), 4);
        assert_eq!(pool.take(103, 1), -1);
        assert_eq!(pool.put(0, 4, 110), 0);
        assert_eq!(pool.put(0, 4, 111), 1);
        assert_eq!(pool.take(110 + TTL, 3), 4);
        assert_eq!(pool.take(110 + TTL, 3), 1);
        pool.clear();
        assert_eq!(pool.put(0, 4, 30000), -1);
    }
    #[test]
    fn receive_bound_is_checked_before_allocation() {
        for (size, want) in [(0u32, -1), (MAX, MAX as i32), (MAX + 1, -1), (u32::MAX, -1)] {
            assert_eq!(
                unsafe { rd_rpc_frame(size.to_be_bytes().as_ptr(), 4, std::ptr::null_mut()) },
                want
            );
        }
    }
}
