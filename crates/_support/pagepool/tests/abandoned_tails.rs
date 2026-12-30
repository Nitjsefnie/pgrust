//! A dead thread's runs that still hold blocks give their pages past the last one back once no thread adopted them from
//! one sweep to the next; the blocks stay as written and the runs take again. A binary of its own.
#![cfg(all(feature = "global", target_os = "linux"))]

use core::alloc::{GlobalAlloc, Layout};
use pagepool::PoolAlloc;
use std::collections::BTreeMap;

#[global_allocator]
static A: PoolAlloc = PoolAlloc;

const RUN: usize = 64 << 10;
const SIZE: usize = 768;
const PAGE: usize = 4096;

fn take(n: usize, v: u8) -> Vec<usize> {
    let l = Layout::from_size_align(SIZE, 8).unwrap();
    // SAFETY: a non-zero layout; each block is ours to write.
    (0..n)
        .map(|_| unsafe {
            let p = A.alloc(l);
            core::ptr::write_bytes(p, v, SIZE);
            p
        } as usize)
        .collect()
}

fn give(p: usize) {
    // SAFETY: a block of `take`, freed once.
    unsafe { A.dealloc(p as *mut u8, Layout::from_size_align(SIZE, 8).unwrap()) };
}

fn hold(blocks: &[usize], v: u8) -> bool {
    // SAFETY: live blocks of `take`.
    blocks.iter().all(|&p| {
        unsafe { core::slice::from_raw_parts(p as *const u8, SIZE) }
            .iter()
            .all(|&b| b == v)
    })
}

#[test]
fn abandoned_tails() {
    let kept = std::thread::spawn(|| {
        let mut runs: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        take(400, 7)
            .into_iter()
            .for_each(|p| runs.entry(p & !(RUN - 1)).or_default().push(p));
        let mut kept = Vec::new();
        for mut v in runs.into_values() {
            v.sort();
            v.drain(3.min(v.len())..).for_each(give);
            kept.extend(v);
        }
        kept
    })
    .join()
    .unwrap();
    let mut tails: BTreeMap<usize, usize> = BTreeMap::new();
    for &p in &kept {
        let e = tails.entry(p & !(RUN - 1)).or_default();
        *e = (*e).max((p + SIZE).next_multiple_of(PAGE));
    }
    assert!(tails.len() >= 4, "{tails:?}");
    let resident = || {
        tails
            .iter()
            .map(|(run, &keep)| {
                pagepool::residency_seam(keep, run + RUN - keep, false)
                    .expect("a reading")
                    .0
            })
            .sum::<usize>()
    };
    let before = resident();
    assert!(before > 0, "the freed blocks' pages were resident");
    pagepool::flush_remote();
    assert_eq!(resident(), before, "the first sweep only marks the runs");
    pagepool::flush_remote();
    assert_eq!(resident(), 0, "the second gives the tails back");
    assert!(hold(&kept, 7));

    let more = std::thread::spawn(|| take(600, 9)).join().unwrap();
    let mut all = [&kept[..], &more[..]].concat();
    all.sort();
    assert!(
        all.windows(2).all(|w| w[0] + SIZE <= w[1]),
        "blocks are distinct"
    );
    assert!(
        more.iter().any(|p| tails.contains_key(&(p & !(RUN - 1)))),
        "a cut run serves takes again"
    );
    assert!(hold(&kept, 7) && hold(&more, 9));
    all.into_iter().for_each(give);
}
