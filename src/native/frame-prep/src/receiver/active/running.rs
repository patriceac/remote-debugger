//! Cancellation belongs to the authenticated grant, including when a
//! controller sends the cancel request over a second encrypted connection.
use super::{Arc, AtomicBool, Duration, Instant, Mutex, Ordering};
use std::collections::{HashMap, hash_map::Entry};

#[derive(Default)]
pub(super) struct Running(Mutex<HashMap<String, Arc<AtomicBool>>>);

pub(super) struct Job<'a> {
    owner: Arc<Running>,
    id: &'a str,
    live: Arc<AtomicBool>,
    deadline: Instant,
}

impl Running {
    pub fn begin<'a>(self: &Arc<Self>, id: &'a str, seconds: i64) -> Option<Job<'a>> {
        let mut jobs = self.0.lock().ok()?;
        let Entry::Vacant(slot) = jobs.entry(id.into()) else {
            return None;
        };
        Some(Job {
            owner: self.clone(),
            id,
            live: slot.insert(Arc::new(AtomicBool::new(true))).clone(),
            deadline: Instant::now() + Duration::from_secs(seconds.clamp(1, 43_200) as u64),
        })
    }

    pub fn cancel(&self, id: &str) {
        if let Ok(jobs) = self.0.lock()
            && let Some(live) = jobs.get(id)
        {
            live.store(false, Ordering::Release);
        }
    }

    pub fn cancel_all(&self) {
        for live in self.0.lock().unwrap_or_else(|e| e.into_inner()).values() {
            live.store(false, Ordering::Release);
        }
    }
}

impl Job<'_> {
    pub fn permit(&self) -> impl Fn() -> bool + Clone + use<> {
        let live = self.live.clone();
        let until = self.deadline;
        move || live.load(Ordering::Acquire) && Instant::now() < until
    }
}

impl Drop for Job<'_> {
    fn drop(&mut self) {
        // A dropped request may still have work on a blocking thread.
        self.live.store(false, Ordering::Release);
        if let Ok(mut jobs) = self.owner.0.lock() {
            jobs.remove(self.id);
        }
    }
}

#[test]
fn cancel_is_scoped_and_an_old_callback_never_borrows_a_reused_id() {
    let a = Arc::new(Running::default());
    let b = Arc::new(Running::default());
    let mut job = a.begin("one", 2).unwrap();
    let old = job.permit();
    assert!(a.begin("one", 2).is_none());
    b.cancel("one");
    assert!(old());
    job.deadline = Instant::now();
    assert!(!job.permit()());
    a.cancel("one");
    assert!(!old());
    drop(job);
    let next = a.begin("one", 2).unwrap();
    let current = next.permit();
    assert!(current() && !old());
    a.cancel_all();
    assert!(!current());
    drop(next);
    assert!(!current());
}
