//! The short road of small blocks posts what the long one does. Its own binary: the global allocator.
#![cfg(all(feature = "pool-global", target_os = "linux"))]

use init_small::oom::Rescue;
use memledger::{account_row, bind_backend, fold, round_pending, unbind_backend, Acct};
use std::alloc::{alloc, alloc_zeroed, dealloc, realloc, Layout};

#[global_allocator]
static A: Rescue<pagepool::PoolAlloc> = Rescue(pagepool::PoolAlloc);

/// Random takes, resizes and frees; the ledger against the layouts of the live blocks.
fn walk() {
    let me = Acct::backend(3992);
    // this thread's rounding as it folds it: the account is the process's, and libtest's main thread posts to it too
    let mut rounded = 0;
    let mut held = || {
        rounded += round_pending();
        fold();
        (account_row(me).account_bytes, rounded)
    };
    let mut live: [Option<(*mut u8, Layout, u8)>; 64] = [None; 64];
    let full = |p: *mut u8, n: usize, b: u8| (0..n).all(|i| unsafe { *p.add(i) } == b);
    let start = held();
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = |n: usize| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x % n as u64) as usize
    };
    // SAFETY: every block is used within its layout and freed once with it.
    unsafe {
        for i in 0..4000 {
            let (at, b) = (next(64), i as u8);
            let l = Layout::from_size_align(1 + next(1500), 1 << next(5)).unwrap();
            live[at] = match live[at] {
                None => {
                    let p = if next(2) == 0 {
                        alloc(l)
                    } else {
                        alloc_zeroed(l)
                    };
                    p.write_bytes(b, l.size());
                    Some((p, l, b))
                }
                Some((p, old, was)) if next(3) == 0 => {
                    let p = realloc(p, old, l.size());
                    assert!(
                        full(p, old.size().min(l.size()), was),
                        "a resized block keeps its bytes"
                    );
                    p.write_bytes(b, l.size());
                    Some((
                        p,
                        Layout::from_size_align_unchecked(l.size(), old.align()),
                        b,
                    ))
                }
                Some((p, old, was)) => {
                    assert!(full(p, old.size(), was), "no other block wrote here");
                    dealloc(p, old);
                    None
                }
            };
        }
        let sum = |f: fn(Layout) -> usize| {
            live.iter()
                .flatten()
                .map(|&(_, l, _)| f(l) as i64)
                .sum::<i64>()
        };
        let (size, good) = (
            sum(|l| l.size()),
            sum(|l| pagepool::good_size(l.size(), l.align())),
        );
        let now = held();
        assert_eq!((now.0 - start.0, now.1 - start.1), (size, good - size));
        for (p, l, _) in live.iter_mut().filter_map(Option::take) {
            dealloc(p, l);
        }
        assert_eq!(held(), start);
        let z = alloc(Layout::new::<[u8; 200]>());
        z.write_bytes(7, 200);
        dealloc(z, Layout::new::<[u8; 200]>());
        let z = alloc_zeroed(Layout::new::<[u8; 200]>());
        assert!(
            full(z, 200, 0),
            "a zeroed block reads zero where another one was"
        );
        dealloc(z, Layout::new::<[u8; 200]>());
    }
}

#[test]
fn the_short_road_posts_what_the_long_one_does() {
    init_small::oom::charge_usable_layout(true, pagepool::good_size);
    init_small::oom::set_cache_test(pagepool::is_cache);
    bind_backend(3992, 8200 + 3992);
    walk();
    // counted blocks take the long road
    init_small::oom::count_allocations(true, Some(|p| pagepool::usable_size(p)));
    walk();
    init_small::oom::count_allocations(false, None);
    unbind_backend();
}

/// `perf stat -e instructions:u` over this binary, for the cost of a pair (`-- --ignored pairs`).
#[test]
#[ignore = "a measurement"]
fn pairs() {
    init_small::oom::charge_usable_layout(true, pagepool::good_size);
    init_small::oom::set_cache_test(pagepool::is_cache);
    bind_backend(3993, 8200 + 3993);
    let n: usize = std::env::var("PAIRS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    for i in 0..n {
        core::hint::black_box(Box::new([i as u64; 3]));
    }
    unbind_backend();
}
