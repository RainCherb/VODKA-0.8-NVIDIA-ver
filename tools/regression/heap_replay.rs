//! Offline differential harness for VODKA 0.8.0 heap selection vs 0.7.7.
//!
//! Build and run with Rust 2024:
//!     rustc -O --edition 2024 heap_replay.rs -o heap_replay
//!     ./heap_replay
//!
//! Takes and returns are from the respective VODKA sources, with probes
//! inserted on each range visited. Driver handles, platform selection,
//! growth coordination, clocks, worker scheduling and D3D12 calls are mocked.
//! The 8/10/12 GiB inputs only drive the existing heap-size policy. The 10
//! and 12 GiB cases therefore intentionally use the same heap sizes.
//! This is an algorithm test, not a graphics, VRAM-use or frame-rate benchmark.
//! SPDX-License-Identifier: GPL-3.0-or-later
#![allow(dead_code)]
use std::collections::BTreeMap;
use std::sync::{
    Mutex, MutexGuard,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed},
};
mod probes {
    thread_local! { static SEEN: std::cell::Cell<u64> = const {std::cell::Cell::new(0)}; }
    pub fn clear() {
        SEEN.set(0)
    }
    pub fn probe() {
        SEEN.set(SEEN.get() + 1)
    }
    pub fn count() -> u64 {
        SEEN.get()
    }
}
type ID3D12Heap = u64;
type ID3D12Device = ();
static WINDOWS: AtomicBool = AtomicBool::new(true);
static NVIDIA: AtomicBool = AtomicBool::new(true);
static WINE: AtomicBool = AtomicBool::new(false);
static SIZE: AtomicU64 = AtomicU64::new(64 << 20);
const STEP: u64 = 64 << 10;
const MOST: u64 = 32 << 20;
const SMALL_CARD: u64 = 10 << 30;
const HEAP: u64 = 128 << 20;
const SMALL_CARD_HEAP: u64 = 64 << 20;
const FIXED_TILE_HEAP: u64 = 4 << 20;
mod host {
    pub fn now_ms() -> u64 {
        1
    }
    pub fn on_wine() -> bool {
        super::WINE.load(super::Relaxed)
    }
}
mod larp_shader {
    pub mod emit {
        pub fn host_nvidia() -> bool {
            super::super::NVIDIA.load(super::super::Relaxed)
        }
    }
}
mod perf_flags {
    pub fn heap_grow_one() -> bool {
        true
    }
    pub fn upload_heap_retain() -> bool {
        true
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Card,
    Upload,
    ReadBack,
    Shared,
    CardTilesFixed,
}
impl Kind {
    fn on_card(self) -> bool {
        matches!(self, Kind::Card | Kind::CardTilesFixed)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Growth {
    Ready,
    RetryAfter(u64),
}
fn release(_kind: Kind, _heap: Option<Heap>) {
    panic!("no speculative heap in this test")
}
impl Growth {
    fn allowed(self, _: u64) -> bool {
        true
    }
}
struct Pool {
    heaps: Vec<Option<Heap>>,
    growth: Growth,
}
static POOLS: Mutex<[Pool; 5]> = Mutex::new(
    [const {
        Pool {
            heaps: Vec::new(),
            growth: Growth::Ready,
        }
    }; 5],
);
fn pools() -> MutexGuard<'static, [Pool; 5]> {
    POOLS.lock().unwrap()
}
const UPLOAD_LIMIT: usize = 8;
static UPLOAD_SPARES: AtomicUsize = AtomicUsize::new(UPLOAD_LIMIT);
static GROWN: AtomicU64 = AtomicU64::new(0);
static RETIRED: AtomicU64 = AtomicU64::new(0);
static REFILLS: AtomicU64 = AtomicU64::new(0);
fn retire_heaps(heaps: Vec<(Kind, Heap)>) {
    RETIRED.fetch_add(heaps.len() as u64, Relaxed);
}
fn request_growth(_: &ID3D12Device) {
    REFILLS.fetch_add(1, Relaxed);
}
fn take_or_grow<T>(
    _: Kind,
    _: bool,
    available: impl Fn() -> Option<Option<T>>,
    make: impl FnOnce() -> Option<T>,
) -> Option<T> {
    available().unwrap_or_else(make)
}
fn heap_size_of(k: Kind) -> u64 {
    if k == Kind::CardTilesFixed {
        FIXED_TILE_HEAP
    } else {
        SIZE.load(Relaxed)
    }
}
fn grow(_: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    let size = heap_size_of(kind);
    let heap = GROWN.fetch_add(1, Relaxed);
    let free_bytes = size.checked_sub(len)?;
    let mut free = BTreeMap::new();
    if free_bytes > 0 {
        free.insert(len, free_bytes);
    }
    let made = Heap {
        heap: heap.clone(),
        size,
        free,
        free_bytes,
        empty_since: (len == 0).then(crate::host::now_ms),
    };
    let mut pools = pools();
    let pool = &mut pools[kind as usize];
    // A sweep may have run while a speculative CreateHeap was in the driver.
    if len == 0 && kind == Kind::Upload && !upload_growth_allowed() {
        drop(pools);
        release(kind, Some(made));
        return None;
    }
    if len != 0 && matches!(pool.growth, Growth::RetryAfter(_)) {
        pool.growth = Growth::Ready;
    }
    let number = match pool.heaps.iter().position(Option::is_none) {
        Some(i) => {
            pool.heaps[i] = Some(made);
            i
        }
        None => {
            pool.heaps.push(Some(made));
            pool.heaps.len() - 1
        }
    };
    Some((heap, number, 0))
}

fn heap_size_for(dedicated: u64) -> u64 {
    if dedicated != 0 && dedicated < SMALL_CARD {
        SMALL_CARD_HEAP
    } else {
        HEAP
    }
}

struct Heap {
    heap: ID3D12Heap,
    /// Its size ([`heap_size_of`] its kind).
    size: u64,
    /// Free pieces: offset to length, none touching another.
    free: BTreeMap<u64, u64>,
    /// Their bytes.
    free_bytes: u64,
    /// When a DEFAULT or upload heap became completely free, cleared on reuse.
    empty_since: Option<u64>,
}

impl Heap {
    fn empty(&self) -> bool {
        self.free_bytes == self.size
    }
}

fn upload_growth_allowed() -> bool {
    UPLOAD_SPARES.load(Ordering::Relaxed) == UPLOAD_LIMIT
}

fn needs_room(pool: &Pool) -> bool {
    if pool.growth != Growth::Ready || !upload_growth_allowed() {
        return false;
    }
    let mut chunks = 0u64;
    for h in pool.heaps.iter().flatten() {
        if h.free_bytes < MOST {
            continue;
        }
        for &n in h.free.values() {
            chunks += n / MOST;
            if chunks >= 2 {
                return false;
            }
        }
    }
    true
}

fn should_prefill_upload(one: bool, kind: Kind, pool: &Pool) -> bool {
    one && kind == Kind::Upload && needs_room(pool)
}

fn retire_on_return(
    limit: usize,
    returned: usize,
    mut others: impl Iterator<Item = usize>,
) -> Option<usize> {
    match limit {
        0 => Some(returned),
        1 => others.next(),
        _ => others.nth(limit - 1).map(|_| returned),
    }
}

/// A piece free again: joined with the free pieces beside it. A heap it
/// leaves empty is released unless it is its kind's spare (module comment,
/// "Heaps go back").
fn put_back(kind: Kind, heap: usize, mut at: u64, mut len: u64) {
    let retain = kind == Kind::Upload && crate::perf_flags::upload_heap_retain();
    let released = {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        let Some(Some(h)) = pool.heaps.get_mut(heap) else {
            return;
        };
        h.free_bytes += len;
        if let Some((&before, &n)) = h.free.range(..at).next_back()
            && before + n == at
        {
            h.free.remove(&before);
            at = before;
            len += n;
        }
        if let Some(&n) = h.free.get(&(at + len)) {
            h.free.remove(&(at + len));
            len += n;
        }
        h.free.insert(at, len);
        if !h.empty() {
            return;
        }
        if kind.on_card() || kind == Kind::Upload {
            h.empty_since = Some(crate::host::now_ms());
        }
        let mut others =
            pool.heaps.iter().enumerate().filter_map(|(i, h)| {
                (i != heap && h.as_ref().is_some_and(Heap::empty)).then_some(i)
            });
        let limit = UPLOAD_SPARES.load(Ordering::Relaxed);
        let retire = if kind == Kind::Upload && (retain || limit < UPLOAD_LIMIT) {
            retire_on_return(limit, heap, others)
        } else {
            others.next().map(|_| heap)
        };
        retire.and_then(|i| pool.heaps[i].take())
    };
    // The pool lock is gone before either deferred or immediate destruction.
    if let Some(heap) = released {
        retire_heaps(vec![(kind, heap)]);
    }
}

fn fullest_fit<'a>(
    heaps: impl Iterator<Item = (usize, u64, &'a BTreeMap<u64, u64>)>,
    len: u64,
    prune: bool,
) -> Option<(u64, usize, u64, u64)> {
    let first_fit = |ranges: &BTreeMap<u64, u64>| {
        ranges
            .iter()
            .inspect(|_| {
                probes::probe();
            })
            .find(|&(_, &n)| n >= len)
            .map(|(&at, &n)| (at, n))
    };
    if !prune {
        return heaps
            .filter_map(|(i, free, ranges)| {
                let (at, n) = first_fit(ranges)?;
                Some((free, i, at, n))
            })
            .min_by_key(|&(free, ..)| free);
    }
    let mut best: Option<(u64, usize, u64, u64)> = None;
    for (i, free, ranges) in heaps {
        if free < len || best.is_some_and(|(fewest, ..)| free >= fewest) {
            continue;
        }
        if let Some((at, n)) = first_fit(ranges) {
            best = Some((free, i, at, n));
            if free == len {
                break;
            }
        }
    }
    best
}

fn take_077(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    let one = crate::perf_flags::heap_grow_one();
    // Some(None) is a refusal, not a request for more space.
    let available = || {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        let fullest = pool
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let (&at, &n) = h
                    .free
                    .iter()
                    .inspect(|_| {
                        probes::probe();
                    })
                    .find(|&(_, &n)| n >= len)?;
                Some((h.free_bytes, i, at, n))
            })
            .min_by_key(|&(free, ..)| free);
        if let Some((_, i, at, n)) = fullest
            && let Some(h) = pool.heaps[i].as_mut()
        {
            h.free.remove(&at);
            if n > len {
                h.free.insert(at + len, n - len);
            }
            h.free_bytes -= len;
            h.empty_since = None;
            let result = (h.heap.clone(), i, at);
            // Trigger background upload refill for any allocation size so small
            // command-list scratch chunks cannot drain the pool to zero and hit
            // a synchronous 128 MiB CreateHeap stall on a translator thread.
            let ahead = should_prefill_upload(one, kind, pool);
            return Some(Some((result, ahead)));
        }
        (pool.growth != Growth::Ready && !pool.growth.allowed(crate::host::now_ms()))
            .then_some(None)
    };
    let make = || {
        let made = grow(device, kind, len)?;
        let ahead = one && kind == Kind::Upload && heap_size_of(kind) - len < 2 * MOST;
        Some((made, ahead))
    };
    let (piece, ahead) = take_or_grow(kind, one, available, make)?;
    if ahead && upload_growth_allowed() {
        request_growth(device);
    }
    Some(piece)
}

fn take(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    let one = crate::perf_flags::heap_grow_one();
    // Resolve the platform before taking the shared pool lock.
    let prune =
        WINDOWS.load(Relaxed) && larp_shader::emit::host_nvidia() && !crate::host::on_wine();
    // Some(None) is a refusal, not a request for more space.
    let available = || {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        let heaps = pool.heaps.iter().enumerate().filter_map(|(i, slot)| {
            let h = slot.as_ref()?;
            Some((i, h.free_bytes, &h.free))
        });
        let fullest = fullest_fit(heaps, len, prune);
        if let Some((_, i, at, n)) = fullest
            && let Some(h) = pool.heaps[i].as_mut()
        {
            h.free.remove(&at);
            if n > len {
                h.free.insert(at + len, n - len);
            }
            h.free_bytes -= len;
            h.empty_since = None;
            let result = (h.heap.clone(), i, at);
            // Trigger background upload refill for any allocation size so small
            // command-list scratch chunks cannot drain the pool to zero and hit
            // a synchronous 128 MiB CreateHeap stall on a translator thread.
            let ahead = should_prefill_upload(one, kind, pool);
            return Some(Some((result, ahead)));
        }
        (pool.growth != Growth::Ready && !pool.growth.allowed(crate::host::now_ms()))
            .then_some(None)
    };
    let make = || {
        let made = grow(device, kind, len)?;
        let ahead = one && kind == Kind::Upload && heap_size_of(kind) - len < 2 * MOST;
        Some((made, ahead))
    };
    let (piece, ahead) = take_or_grow(kind, one, available, make)?;
    if ahead && upload_growth_allowed() {
        request_growth(device);
    }
    Some(piece)
}

#[derive(PartialEq, Eq, Debug)]
struct Trace {
    pieces: Vec<(u64, usize, u64)>,
    retired: u64,
    refills: u64,
    grown: u64,
}
fn run(
    f: fn(&(), Kind, u64) -> Option<(u64, usize, u64)>,
    kind: Kind,
    gib: u64,
    n: usize,
) -> (Trace, u64) {
    for p in &mut *pools() {
        p.heaps.clear();
    }
    GROWN.store(0, Relaxed);
    RETIRED.store(0, Relaxed);
    REFILLS.store(0, Relaxed);
    SIZE.store(heap_size_for(gib << 30), Relaxed);
    let mut seed = 0x5ca7_2026_dfe6_3001u64;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        seed >> 32
    };
    let mut active = Vec::new();
    let mut pieces = Vec::new();
    probes::clear();
    for x in 0..n {
        if x % 257 == 0 {
            UPLOAD_SPARES.store([0, 1, 8][(x / 257) % 3], Relaxed);
        }
        let live = if x % 1100 < 40 { 8 } else { 200 };
        while active.len() >= live {
            let (_, slot, at, len) = active.swap_remove(next() as usize % active.len());
            put_back(kind, slot, at, len);
        }
        let max = (heap_size_of(kind).min(MOST)) / STEP;
        let len = match next() % 6 {
            0 => max,
            1 => 1,
            2 => 16,
            3 => next() % max + 1,
            _ => 1 + next() % 48,
        } * STEP;
        let (heap, slot, at) = f(&(), kind, len).unwrap();
        assert!(at + len <= heap_size_of(kind));
        for &(other, _, offset, size) in &active {
            assert!(other != heap || offset + size <= at || at + len <= offset);
        }
        active.push((heap, slot, at, len));
        pieces.push((heap, slot, at));
        if x % 233 == 0 {
            let p = pools();
            for h in p[kind as usize].heaps.iter().flatten() {
                assert_eq!(h.free.values().sum::<u64>(), h.free_bytes);
                assert_eq!(
                    h.free_bytes
                        + active
                            .iter()
                            .filter(|x| x.0 == h.heap)
                            .map(|x| x.3)
                            .sum::<u64>(),
                    h.size
                );
            }
        }
    }
    for (_, slot, at, len) in active {
        put_back(kind, slot, at, len);
    }
    let p = pools();
    let mut kept = 0;
    for h in p[kind as usize].heaps.iter().flatten() {
        assert_eq!(h.free, BTreeMap::from([(0, h.size)]));
        kept += 1;
    }
    assert_eq!(GROWN.load(Relaxed), RETIRED.load(Relaxed) + kept);
    let t = Trace {
        pieces,
        retired: RETIRED.load(Relaxed),
        refills: REFILLS.load(Relaxed),
        grown: GROWN.load(Relaxed),
    };
    (t, probes::count())
}
fn main() {
    let mut b = 0;
    let mut a = 0;
    let mut steps = 0;
    for gib in [8, 10, 12] {
        for k in [
            Kind::Card,
            Kind::ReadBack,
            Kind::Shared,
            Kind::Upload,
            Kind::CardTilesFixed,
        ] {
            let n = 16000;
            let (before, bp) = run(take_077, k, gib, n);
            let (after, ap) = run(take, k, gib, n);
            assert!(before == after);
            assert!(ap <= bp);
            b += bp;
            a += ap;
            steps += n;
            println!(
                "{gib} GiB {k:?} identical {n} allocations + frees; {bp} -> {ap} range probes"
            );
        }
    }
    for (win, nv, wine) in [
        (true, false, false),
        (true, true, true),
        (false, true, false),
        (false, false, false),
    ] {
        WINDOWS.store(win, Relaxed);
        NVIDIA.store(nv, Relaxed);
        WINE.store(wine, Relaxed);
        assert!(run(take_077, Kind::Card, 8, 6000) == run(take, Kind::Card, 8, 6000));
    }
    println!(
        "Total {steps} identical choices and frees, probes {b} -> {a} ({:.1}% fewer); non-target 24000 choices + frees and counts identical.",
        100.0 - 100. * a as f64 / b as f64
    );
}
