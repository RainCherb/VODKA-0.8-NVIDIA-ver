fn landable(line: &[Option<(usize, u64)>], completed: [u64; 2]) -> usize {
    line.iter().position(|f| f.is_some_and(|(q, f)| f > completed[q])).unwrap_or(line.len())
}

/// Called under LINE by the sole relay. Keep a single pair of fence reads
/// per pass. On native NVIDIA avoid preparing a temporary for the entire
/// queue: nothing after the first pending flight can affect this decision.
/// A WRITE or SIGNAL has no fence of its own and never passes a pending RUN.
#[inline]
fn relay_prefix(
    fences: impl ExactSizeIterator<Item = Option<(usize, u64)>>,
    completed: impl FnOnce() -> [u64; 2],
    direct: bool,
) -> Result<usize, (usize, u64)> {
    if !direct {
        let keys: Vec<_> = fences.collect();
        let n = landable(&keys, completed());
        return match (n, keys.first()) {
            (0, Some(Some(key))) => Err(*key),
            _ => Ok(n),
        };
    }
    let complete = completed();
    let len = fences.len();
    for (n, key) in fences.enumerate() {
        if let Some((q, value)) = key && value > complete[q] {
            return if n == 0 { Err((q, value)) } else { Ok(n) };
        }
    }
    Ok(len)
}

/// Reuse storage, never the objects. Drop outsize buffers after a burst,
/// rather than retaining their high-water mark on the worker indefinitely.
const RELAY_REUSE_BYTES: usize = 256 << 10;

#[inline]
fn relay_collect<T>(dst: &mut Vec<T>, src: impl Iterator<Item = T>, reuse: bool) {
    if reuse {
        dst.clear();
        dst.extend(src);
    } else {
        *dst = src.collect();
    }
}

#[inline]
fn relay_reset<T>(dst: &mut Vec<T>, reuse: bool) {
    if reuse && dst.capacity().saturating_mul(std::mem::size_of::<T>()) <= RELAY_REUSE_BYTES {
        dst.clear();
    } else {
        *dst = Vec::new();
    }
}

#[cfg(test)]
mod relay_batch_tests {
    use super::{RELAY_REUSE_BYTES, relay_collect, relay_prefix, relay_reset};
    use std::cell::Cell;

    #[test]
    fn direct_relay_matches_legacy_including_side_effects_and_regressed_fences() {
        let options = [None, Some((0, 1)), Some((1, 1)), Some((0, 3)), Some((1, u64::MAX))];
        let mut line = [None; 6];
        for len in 0..=line.len() {
            for mut id in 0..options.len().pow(len as u32) {
                for key in &mut line[..len] {
                    *key = options[id % options.len()];
                    id /= options.len();
                }
                let keys = line[..len].iter().copied();
                for complete in [[0, 0], [1, 0], [1, 1], [3, 0], [0, u64::MAX], [u64::MAX; 2]] {
                    let old = relay_prefix(keys.clone(), || complete, false);
                    let new = relay_prefix(keys.clone(), || complete, true);
                    assert_eq!(new, old);
                }
            }
        }
    }

    #[test]
    fn direct_relay_stops_at_the_first_pending_item_and_queries_fences_once() {
        for first in 0..=256 {
            let reads = Cell::new(0);
            let line = (0usize..256).map(|i| {
                reads.set(reads.get() + 1);
                (i == first).then_some((1, 4))
            });
            let calls = Cell::new(0);
            let result = relay_prefix(
                line,
                || {
                    calls.set(calls.get() + 1);
                    [9, 3]
                },
                true,
            );
            assert_eq!(result, if first == 0 { Err((1, 4)) } else { Ok(first) });
            assert_eq!(reads.get(), (first + 1).min(256));
            assert_eq!(calls.get(), 1);
        }
    }

    #[test]
    fn relay_storage_reuses_only_the_allocation_and_caps_it() {
        use std::sync::Arc;
        let token = Arc::new(42u64);
        let mut ready = Vec::new();
        relay_collect(&mut ready, (0..8).map(|_| Arc::clone(&token)), true);
        let ptr = ready.as_ptr();
        assert_eq!(Arc::strong_count(&token), 9);
        relay_reset(&mut ready, true);
        assert!(ready.is_empty());
        assert_eq!(Arc::strong_count(&token), 1);
        relay_collect(&mut ready, (0..6).map(|_| Arc::clone(&token)), true);
        assert_eq!(ptr, ready.as_ptr());
        assert_eq!(ready.len(), 6);
        relay_reset(&mut ready, false);
        assert_eq!(ready.capacity(), 0);
        assert_eq!(Arc::strong_count(&token), 1);
        let mut spike = vec![0u8; RELAY_REUSE_BYTES + 1];
        relay_reset(&mut spike, true);
        assert_eq!(spike.capacity(), 0);
    }
}

fn join_ranges(ranges: &mut Vec<(usize, usize)>, more: impl IntoIterator<Item = (usize, usize)>) {
    ranges.extend(more.into_iter().filter(|r| r.0 < r.1));
    ranges.sort_unstable();
    ranges.dedup_by(|next, prev| {
        if next.0 > prev.1 {
            return false;
        }
        prev.1 = prev.1.max(next.1);
        true
    });
}

/// `(owner, from, to)` ranges joined per `owner` where they overlap or touch.
fn join_copy_ranges(
    ranges: &mut Vec<(usize, usize, usize)>,
    more: impl IntoIterator<Item = (usize, usize, usize)>,
) {
    ranges.extend(more.into_iter().filter(|r| r.1 < r.2));
    ranges.sort_unstable();
    let mut kept = 0;
    for i in 0..ranges.len() {
        let (owner, from, to) = ranges[i];
        if kept != 0 && ranges[kept - 1].0 == owner && from <= ranges[kept - 1].2 {
            ranges[kept - 1].2 = ranges[kept - 1].2.max(to);
        } else {
            ranges[kept] = (owner, from, to);
            kept += 1;
        }
    }
    ranges.truncate(kept);
}


use std::sync::Arc;
#[derive(Clone, Debug)]
enum Late { Run(Flight), Write(usize, u64, usize, u64), Signal(u32, u64) }
#[derive(Clone, Debug)]
struct Flight {
    queue: usize,
    fence: u64,
    back: Vec<(Arc<u8>, Vec<(usize, usize)>)>,
    backs: Vec<(usize, usize)>,
    order: Vec<usize>,
    closed: Vec<(Arc<u8>, Vec<(usize, usize)>, Arc<u8>)>,
}
struct Fence(u64);
impl Fence { #[allow(non_snake_case)] unsafe fn GetCompletedValue(&self)->u64 {self.0} }
struct Host { fences:[Fence;2] }
#[derive(Default, Debug)]
struct Line { line:Vec<Late>, in_hand:Vec<(usize, u64, usize)>, settling:bool }
type Closed = (Arc<u8>, Vec<(usize, usize)>, Arc<u8>);
fn closed_in_line(closed: &[Closed]) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
    closed
        .iter()
        .flat_map(|(_, ranges, from)| ranges.iter().map(move |&(a, b)| (std::sync::Arc::as_ptr(from) as usize, a, b)))
}


fn step(line:&mut Line, mut ready:Vec<Late>, native_nvidia:bool, host:&Host)->(Result<(),(usize,u64)>,Vec<Late>){
    let result=loop {
                let fences = line.line.iter().map(|l| match l {
                    Late::Run(flight) => Some((flight.queue, flight.fence)),
                    _ => None,
                });
                // SAFETY: plain queries on this worker's host.
                let completed = || host.fences.each_ref().map(|f| unsafe { f.GetCompletedValue() });
                let n = match relay_prefix(fences, completed, native_nvidia) {
                    Ok(n) => n,
                    Err(first) => break Err(first),
                };
                line.settling = true;
                relay_collect(&mut ready, line.line.drain(..n), native_nvidia);
                let writes = ready.iter().filter_map(|l| match l {
                    Late::Write(at, what, bytes, _) => Some((*at, *what, *bytes)),
                    _ => None,
                });
                relay_collect(&mut line.in_hand, writes, native_nvidia);

    break Ok(());
    };
    (result,ready)
}
fn rebuild(items:&[Late], native_nvidia:bool, written:&mut Vec<(usize,usize)>, by_copy:&mut Vec<(usize,usize,usize)>, lists:&mut usize) {
            // What is still in the air, from the flights that are.
            written.clear();
            by_copy.clear();
            *lists = 0;
            // On native NVIDIA rebuild directly in the existing destinations
            // under the same lock, without two replacement staging vectors.
            let (mut staged, mut staged_by_copy) = (Vec::new(), Vec::new());
            let (ranges, copy_ranges) = if native_nvidia {
                (&mut *written, &mut *by_copy)
            } else {
                (&mut staged, &mut staged_by_copy)
            };
            for item in items.iter() {
                if let Late::Run(flight) = item {
                    *lists += flight.order.len().max(1);
                    for (shadow, r) in &flight.back {
                        let owner = std::sync::Arc::as_ptr(shadow) as usize;
                        ranges.extend(r.iter().copied());
                        copy_ranges.extend(r.iter().map(|&(a, b)| (owner, a, b)));
                    }
                    ranges.extend(flight.backs.iter().copied());
                    copy_ranges.extend(flight.backs.iter().map(|&(a, b)| (0, a, b)));
                    for (owner, a, b) in closed_in_line(&flight.closed) {
                        ranges.push((a, b));
                        copy_ranges.push((owner, a, b));
                    }
                }
            }
            if native_nvidia {
                // Both join functions filter incoming spans only. Preserve
                // those checks for entries already in the destinations.
                written.retain(|r| r.0 < r.1);
                by_copy.retain(|r| r.1 < r.2);
            }
            join_ranges(written, staged);
            join_copy_ranges(by_copy, staged_by_copy);

}
fn flight(queue:usize,fence:u64,seed:usize)->Late{
    let own=Arc::new(55u8); let oth=Arc::new(66u8);
    let spans = (0..(seed%13)).map(|k| ((seed*7+k*7)%29, (seed*31+k*11)%37)).collect::<Vec<_>>();
    Late::Run(Flight{queue,fence,backs:vec![(0, 5), (5,8), (9,9), (12,16), (19,17), (999,usize::MAX)],order:vec![0;seed%4],closed:vec![(Arc::clone(&own), spans.clone(), Arc::clone(&oth))], back:vec![(own.clone(),spans.clone()),(oth,spans)]})
}
fn full(n:usize)->Vec<Late>{
    (0..n).map(|i| match i%4 {
        0=>flight(i/4%2,(i/4) as u64,i),
        1=> Late::Write(i, i as u64, 8, i as u64),
        2=> Late::Signal(0,i as u64),
        _=> Late::Write(i*2, 1, 4, i as u64),
    }).collect()
}
#[test]
fn same_ranges_mixed_owners_stale_outputs_invalid_intervals_markers_and_writes(){
    let all=full(313);
    let mut a=vec![(7,8)];let mut b=vec![(0,7,8)];let mut n=12;
    let mut c=vec![(2,5)];let mut d=vec![(42, 8,9)];let mut m=2;
    for start in 0..=all.len() {
        for len in [0,1,2,7,16,128,313] {
             let records=&all[start..(start+len).min(all.len())];
             rebuild(records,false,&mut a,&mut b,&mut n);
             rebuild(records,true,&mut c,&mut d,&mut m);
             assert_eq!((&a,&b,n),(&c,&d,m));
        }
    }
}
#[test]
fn same_order_and_pending_writes_over_batches(){
    for native_nvidia in [false,true] {
        let mut q=Line{line:full(256),..Default::default()};
        let mut ready=Vec::new();
        for n in 0..64 {
            let h=Host { fences: [Fence(n),Fence(n)]};
            let (r,mut items)=step(&mut q, ready, native_nvidia,&h);
            assert_eq!(r,Ok(()));assert_eq!(items.len(),4);assert_eq!(q.line.len(),256-4*(n as usize+1));
            assert!(matches!(&items[0],Late::Run(f) if f.fence==n));
            assert!(matches!(items[1],Late::Write(_,a,_,_) if a==4*n+1));
            assert!(matches!(items[2],Late::Signal(_,a) if a==4*n+2));
            assert!(matches!(items[3],Late::Write(_,_,_,a) if a==4*n+3));
            assert_eq!(q.in_hand.len(),2);
            assert_eq!(q.in_hand[0], (4*n as usize + 1,4*n+1, 8));
            relay_reset(&mut items,native_nvidia);relay_reset(&mut q.in_hand,native_nvidia);
            ready=items;
        }
    }
}
use std::alloc::{System,GlobalAlloc,Layout};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
static COUNT: AtomicU64 = AtomicU64::new(0);
struct Counting;
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self,l:Layout)->*mut u8 {COUNT.fetch_add(1,Relaxed);unsafe{System.alloc(l)}}
    unsafe fn dealloc(&self,p:*mut u8,l:Layout){unsafe{System.dealloc(p,l)}}
    unsafe fn realloc(&self,p:*mut u8,l:Layout,n:usize)->*mut u8 {COUNT.fetch_add(1,Relaxed);unsafe{System.realloc(p,l,n)}}
}
#[global_allocator]
static ALLOC:Counting=Counting;
fn main(){
    use std::hint::black_box;
    for direct in [false,true] {
        let mut q=Line { line:full(64), ..Default::default() };
        let mut ready=Vec::new();
        let host=Host{fences:[Fence(0),Fence(0)]};
        let mut a=Vec::new();let mut b=Vec::new(); let mut n=0;
        for i in 0..10_001 {
            if i==1 { COUNT.store(0,Relaxed); }
            let (r,mut items)=if direct {step(black_box(&mut q),ready,true,black_box(&host))} else {old_step(black_box(&mut q),black_box(&host))};
            assert_eq!(r,Ok(())); assert_eq!(items.len(),4);
            if direct { rebuild(black_box(&q.line),true, &mut a, &mut b, &mut n); } else { old_rebuild(black_box(&q.line), &mut a, &mut b, &mut n); }
            black_box((&a,&b,n));
            // Restore the test queue in place; no additional allocations.
            q.line.append(&mut items); q.line.rotate_right(4);
            relay_reset(&mut items,direct);relay_reset(&mut q.in_hand,direct);
            ready=items;
        }
        let count=COUNT.load(Relaxed);
        println!("optimized_vs_077={direct}: {count} allocations/reallocations per 10,000 steady-state batches, 64 entries including 4 ready");
        if direct { assert_eq!(count,0); } else { assert!(count>=50_000); }
    }
}mod queues { pub const GRAPHICS:usize=0; }
fn old_step(line:&mut Line,host:&Host)->(Result<(),(usize,u64)>,Vec<Late>){
    let result=loop {
                let fences: Vec<Option<(usize, u64)>> = line
                    .line
                    .iter()
                    .map(|l| match l {
                        Late::Run(flight) => Some((flight.queue, flight.fence)),
                        _ => None,
                    })
                    .collect();
                // SAFETY: plain queries.
                let completed = host.fences.each_ref().map(|f| unsafe { f.GetCompletedValue() });
                let n = landable(&fences, completed);
                if n == 0 {
                    // The first thing is a flight the card has not run.
                    break Err(fences[0].unwrap_or((crate::queues::GRAPHICS, 0)));
                }
                line.settling = true;
                let items: Vec<Late> = line.line.drain(..n).collect();
                line.in_hand = items
                    .iter()
                    .filter_map(|l| match l {
                        Late::Write(at, what, bytes, _) => Some((*at, *what, *bytes)),
                        _ => None,
                    })
                    .collect();

        break Ok(items);
    };
    match result { Ok(items)=>(Ok(()),items),Err(e)=>(Err(e),Vec::new()) }
}
fn old_rebuild(items:&[Late],written:&mut Vec<(usize,usize)>, by_copy:&mut Vec<(usize,usize,usize)>, lists:&mut usize) {
            // What is still in the air, from the flights that are.
            written.clear();
            by_copy.clear();
            *lists = 0;
            let mut ranges = Vec::new();
            let mut copy_ranges = Vec::new();
            for item in items.iter() {
                if let Late::Run(flight) = item {
                    *lists += flight.order.len().max(1);
                    for (shadow, r) in &flight.back {
                        let owner = std::sync::Arc::as_ptr(shadow) as usize;
                        ranges.extend(r.iter().copied());
                        copy_ranges.extend(r.iter().map(|&(a, b)| (owner, a, b)));
                    }
                    ranges.extend(flight.backs.iter().copied());
                    copy_ranges.extend(flight.backs.iter().map(|&(a, b)| (0, a, b)));
                    for (owner, a, b) in closed_in_line(&flight.closed) {
                        ranges.push((a, b));
                        copy_ranges.push((owner, a, b));
                    }
                }
            }
            join_ranges(written, ranges);
            join_copy_ranges(by_copy, copy_ranges);

}
#[test]
fn original_and_optimized_state_equal_on_seeded_trace(){
    let mut seed=2147483647u64;
    let next=|r:&mut u64|{*r=r.wrapping_mul(6364136223846793005).wrapping_add(1); (*r>>32) as usize};
    let mut left=(Vec::new(),Vec::new(),0);
    let mut right=(Vec::new(),Vec::new(),0);
    let mut ready=Vec::new();
    for _ in 0..4000 {
        let n=1+next(&mut seed)%96;
        let mut old_q=Line{line:full(n),..Default::default()};
        let mut new_q=Line{line:old_q.line.clone(),..Default::default()};
        let (g,c)=((next(&mut seed)%32) as u64,(next(&mut seed)%32) as u64);
        let host=Host{fences:[Fence(g),Fence(c)]};
        let (orig,key)=old_step(&mut old_q,&host);
        let (opt,mut batch)=step(&mut new_q,ready,true,&host);
        assert_eq!(orig,opt);
        assert_eq!(key.len(),batch.len());assert_eq!(old_q.in_hand,new_q.in_hand);
        assert_eq!(old_q.settling,new_q.settling);
        old_rebuild(&old_q.line,&mut left.0,&mut left.1,&mut left.2);
        rebuild(&new_q.line,true,&mut right.0,&mut right.1,&mut right.2);
        assert_eq!(left,right);
        relay_reset(&mut batch,true);ready=batch;
    }
}
