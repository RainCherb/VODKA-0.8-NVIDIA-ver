//! Bound shader-visible heap range history (skuza-oss/vodka#2886).
//! Keep the current table and at most one snapshot per reading thread.
//! These are addresses only: no D3D object or title memory is owned.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

type Table = Option<Arc<Vec<(u64, u64, usize)>>>;

pub(super) struct Registry {
    generation: AtomicU64,
    current: RwLock<Table>,
}

pub(super) static HEAPS: Registry = Registry::new();

struct Reader {
    generation: u64,
    table: Table,
}

impl Reader {
    const fn new() -> Self {
        Self {
            generation: 0,
            table: None,
        }
    }
}

fn find(table: &Table, handle: u64) -> Option<usize> {
    // Overlapping placements resolve in registration order.
    table
        .as_ref()?
        .iter()
        .find_map(|&(start, end, at)| (start <= handle && handle < end).then_some(at))
}

impl Registry {
    const fn new() -> Self {
        Self {
            generation: AtomicU64::new(0),
            current: RwLock::new(None),
        }
    }

    // Writers are serialized by current. Never wrap to an old reader's
    // generation: at saturation all readers refresh on every call.
    fn publish(&self) {
        let next = self.generation.load(Ordering::Relaxed).saturating_add(1);
        self.generation.store(next, Ordering::Release);
    }

    pub(super) fn add(&self, start: u64, end: u64, heap: usize) {
        let mut current = self.current.write().unwrap_or_else(|e| e.into_inner());
        Arc::make_mut(current.get_or_insert_with(Arc::default)).push((start, end, heap));
        self.publish();
    }

    pub(super) fn remove(&self, heap: usize) {
        let mut current = self.current.write().unwrap_or_else(|e| e.into_inner());
        let Some(table) = current.as_mut() else {
            return;
        };
        let Some(index) = table.iter().position(|&(_, _, at)| at == heap) else {
            return;
        };
        if table.len() == 1 {
            *current = None;
        } else {
            Arc::make_mut(table).remove(index);
        }
        self.publish();
    }

    // Dynamic slot retirement needs to exclude deregistration throughout
    // the operation. It must not use a thread-local snapshot.
    pub(super) fn while_registered(&self, heap: usize, use_heap: impl FnOnce()) {
        let current = self.current.read().unwrap_or_else(|e| e.into_inner());
        if current
            .as_ref()
            .is_some_and(|table| table.iter().any(|&(_, _, at)| at == heap))
        {
            use_heap();
        }
    }

    fn uncached(&self, handle: u64) -> Option<usize> {
        find(
            &self.current.read().unwrap_or_else(|e| e.into_inner()),
            handle,
        )
    }

    #[inline]
    fn lookup(&self, reader: &RefCell<Reader>, handle: u64) -> Option<usize> {
        let Ok(mut reader) = reader.try_borrow_mut() else {
            return self.uncached(handle);
        };
        // Common path: one acquire, no lock, no shared reference count.
        let generation = self.generation.load(Ordering::Acquire);
        if generation != reader.generation || generation == u64::MAX {
            let current = self.current.read().unwrap_or_else(|e| e.into_inner());
            // Read the matching generation under the lock: another writer
            // may have published between our first load and the lock.
            reader.table.clone_from(&current);
            reader.generation = self.generation.load(Ordering::Relaxed);
        }
        find(&reader.table, handle)
    }
}

#[inline]
pub(super) fn lookup(handle: u64) -> Option<usize> {
    thread_local! {
        static READER: RefCell<Reader> = const { RefCell::new(Reader::new()) };
    }
    // A lookup from a TLS destructor may run after this thread's reader.
    READER
        .try_with(|reader| HEAPS.lookup(reader, handle))
        .unwrap_or_else(|_| HEAPS.uncached(handle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v086_shader_ranges_respect_first_match_boundaries_and_retirement_lock() {
        let registry = Registry::new();
        let reader = RefCell::new(Reader::new());
        assert_eq!(registry.lookup(&reader, 10), None);
        registry.add(10, 30, 1);
        registry.add(20, 40, 2);
        assert_eq!(registry.lookup(&reader, 9), None);
        assert_eq!(registry.lookup(&reader, 10), Some(1));
        assert_eq!(registry.lookup(&reader, 29), Some(1));
        assert_eq!(registry.lookup(&reader, 30), Some(2));
        assert_eq!(registry.lookup(&reader, 40), None);
        let mut called = false;
        registry.while_registered(1, || {
            assert!(registry.current.try_write().is_err());
            called = true;
        });
        assert!(called);
        registry.remove(1);
        registry.while_registered(1, || panic!("retired heap"));
        let busy = reader.borrow_mut();
        assert_eq!(registry.lookup(&reader, 20), Some(2));
        drop(busy);
        assert_eq!(registry.lookup(&reader, 20), Some(2));
        registry.remove(2);
        assert_eq!(registry.lookup(&reader, 20), None);
    }

    #[test]
    fn v086_shader_ranges_reclaim_history_after_the_last_reader_refreshes() {
        let registry = Registry::new();
        let reader = RefCell::new(Reader::new());
        registry.add(100, 200, 1);
        assert_eq!(registry.lookup(&reader, 150), Some(1));
        let old = Arc::downgrade(reader.borrow().table.as_ref().unwrap());
        std::thread::scope(|scope| {
            scope.spawn(|| {
                registry.remove(1);
                for at in 2..=10_000 {
                    registry.add(100, 200, at);
                    let retired =
                        Arc::downgrade(registry.current.read().unwrap().as_ref().unwrap());
                    registry.remove(at);
                    assert!(retired.upgrade().is_none());
                }
                registry.add(100, 200, 10_001);
            });
        });
        assert!(
            old.upgrade().is_some(),
            "old reader still owns its range table"
        );
        assert_eq!(registry.lookup(&reader, 150), Some(10_001));
        assert!(old.upgrade().is_none(), "historical range table leaked");
    }

    #[test]
    fn v086_shader_ranges_refresh_concurrent_readers_after_publication() {
        let registry = Registry::new();
        let readers = 8;
        let fence = std::sync::Barrier::new(readers + 1);
        registry.add(0, 64, 1);
        std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for _ in 0..readers {
                workers.push(scope.spawn(|| {
                    let reader = RefCell::new(Reader::new());
                    let first = registry.lookup(&reader, 1);
                    fence.wait();
                    fence.wait();
                    (first, registry.lookup(&reader, 1))
                }));
            }
            fence.wait();
            registry.remove(1);
            registry.add(0, 64, 2);
            fence.wait();
            for worker in workers {
                assert_eq!(worker.join().unwrap(), (Some(1), Some(2)));
            }
        });
    }
}
