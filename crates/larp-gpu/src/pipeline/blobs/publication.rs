//! Per-creation handoff. A retained PSO is published before extraction, so a
//! waiting draw doesn't wait on GetCachedBlob or a full writer queue.
//! There is no queue lock here, and a panic cannot leak a job to the next PSO.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

enum State<T> {
    Idle,
    Open,
    Stored(T),
}

pub(super) struct Slot<T>(Cell<State<T>>);

impl<T> Slot<T> {
    pub(super) const fn new() -> Self {
        Self(Cell::new(State::Idle))
    }

    /// The caller still owns the original PSO. Clone a handle only for a
    /// valid, in-scope handoff; nested creations have independent slots.
    pub(super) fn stage(&self, value: impl FnOnce() -> T) -> bool {
        let state = self.0.replace(State::Idle);
        if matches!(state, State::Open) {
            self.0.set(State::Stored(value()));
            true
        } else {
            self.0.set(state);
            false
        }
    }

    pub(super) fn capture(&self, publish: impl FnOnce()) -> Option<T> {
        struct Reset<'a, T>(&'a Cell<State<T>>, State<T>);
        impl<T> Drop for Reset<'_, T> {
            fn drop(&mut self) {
                self.0.set(std::mem::replace(&mut self.1, State::Idle));
            }
        }
        let _restore = Reset(&self.0, self.0.replace(State::Open));
        publish();
        match self.0.replace(State::Idle) {
            State::Stored(job) => Some(job),
            _ => None,
        }
    }
}

/// Bound queued references separately from byte-backed writer jobs.
/// A dropped job (including send failure) returns its slot.
pub(super) struct Permit<'a>(&'a AtomicUsize);

impl<'a> Permit<'a> {
    pub(super) fn take(count: &'a AtomicUsize, limit: usize) -> Option<Self> {
        count.fetch_update(Relaxed, Relaxed, |n| (n < limit).then(|| n + 1)).ok()?;
        Some(Self(count))
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, OnceLock, mpsc};
    use std::time::Duration;

    #[test]
    fn published_before_a_stalled_save_and_no_duplicate_extraction() {
        let published = Arc::new(OnceLock::new());
        let reader = published.clone();
        let (entered, saving) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let slot = Slot::new();
            let pending = slot.capture(|| {
                assert!(slot.stage(|| 42));
                assert!(!slot.stage(|| panic!("must not overwrite the first job")));
                published.set(42).unwrap();
            });
            entered.send(pending).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        assert_eq!(saving.recv_timeout(Duration::from_secs(5)), Ok(Some(42)));
        assert_eq!(reader.get(), Some(&42));
        resume.send(()).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn nested_and_interrupted_publications_never_cross() {
        let slot = Slot::new();
        assert!(!slot.stage(|| unreachable!()));
        let outer = slot.capture(|| {
            assert!(slot.stage(|| "old"));
            assert_eq!(slot.capture(|| assert!(slot.stage(|| "nested"))), Some("nested"));
            let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                slot.capture(|| {
                    assert!(slot.stage(|| "bad"));
                    panic!("interrupted creation");
                });
            }));
            assert!(interrupted.is_err());
        });
        assert_eq!(outer, Some("old"));
        assert_eq!(slot.capture(|| {}), None);
        assert!(!slot.stage(|| unreachable!()));
    }

    #[test]
    fn bounded_handoffs_release_capacity_on_full_and_disconnect() {
        let count = AtomicUsize::new(0);
        let first = Permit::take(&count, 1).unwrap();
        assert!(Permit::take(&count, 1).is_none());
        assert_eq!(count.load(Relaxed), 1);
        let (tx, rx) = mpsc::channel();
        drop(rx);
        assert!(tx.send(first).is_err());
        assert_eq!(count.load(Relaxed), 0);
        assert!(Permit::take(&count, 1).is_some());
        assert_eq!(count.load(Relaxed), 0);
    }
}
