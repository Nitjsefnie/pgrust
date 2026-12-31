//! An idle cut gives back the whole pages between a run's used blocks, too: rounds of random takes, frees (here and on
//! another thread) and cuts keep every live block's bytes and hand out no block twice. A binary of its own: `PoolAlloc`
//! is its global allocator.
#![cfg(all(feature = "global", target_os = "linux"))]

use core::alloc::{GlobalAlloc, Layout};
use pagepool::PoolAlloc;

#[global_allocator]
static A: PoolAlloc = PoolAlloc;

const PAGE: usize = 4096;

fn cut() -> usize {
    let (mut gone, mut more) = pagepool::idle_tails(false);
    while more {
        let (g, m) = pagepool::idle_tails(true);
        (gone, more) = (gone + g, m);
    }
    gone
}

fn resident(at: usize) -> usize {
    pagepool::residency_seam(at, PAGE, false)
        .expect("a reading")
        .0
}

/// A live block: its first and last 8 bytes (one word in the smallest class) hold its address turned by its age.
struct Live(usize, usize, usize);

impl Live {
    fn take(l: Layout, age: usize) -> Live {
        // SAFETY: a non-zero layout; the block holds a word at each end.
        unsafe {
            let p = A.alloc(l) as usize;
            assert!(p != 0);
            let b = Live(p, l.size(), age);
            (p as *mut usize).write(b.word());
            ((p + l.size() - 8) as *mut usize).write(b.word());
            b
        }
    }
    fn word(&self) -> usize {
        self.0.rotate_left(17) ^ self.2
    }
    fn check(&self) {
        // SAFETY: a live block, both words written at its take.
        let (a, b) = unsafe {
            (
                (self.0 as *const usize).read(),
                ((self.0 + self.1 - 8) as *const usize).read(),
            )
        };
        assert_eq!(
            (a, b),
            (self.word(), self.word()),
            "block {:#x} of {}",
            self.0,
            self.1
        );
    }
    fn give(self) {
        self.check();
        // SAFETY: ours, given once.
        unsafe {
            A.dealloc(
                self.0 as *mut u8,
                Layout::from_size_align(self.1, 8).unwrap(),
            )
        };
    }
}

#[test]
fn idle_holes() {
    pagepool::hooks::idle_tail_switch(true);
    for size in [8usize, 16, 48, 112, 320, 768, 1024] {
        let l = Layout::from_size_align(size, 8).unwrap();
        let mut seed = 0x9e37_79b9_7f4a_7c15u64 ^ size as u64;
        let mut rnd = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 20) as usize % n
        };
        let mut live: Vec<Live> = Vec::with_capacity(1 << 16);
        let mut between = 0;
        for round in 0..24 {
            for i in 0..(256 << 10) / size {
                live.push(Live::take(l, round << 32 | i));
            }
            let mut at: Vec<usize> = live.iter().map(|b| b.0).collect();
            at.sort_unstable();
            assert!(
                at.windows(2).all(|w| w[0] + size <= w[1]),
                "no block is handed out twice"
            );
            // most go: whole stretches of them, so that pages between used ones empty; a part on another thread
            let (mut kept, mut far) = (Vec::with_capacity(1 << 16), Vec::with_capacity(1 << 16));
            live.sort_unstable_by_key(|b| b.0);
            let mut run = (0, 0);
            for b in live.drain(..) {
                if run.0 == 0 {
                    run = (1 + rnd(3 * PAGE / size), rnd(6));
                }
                run.0 -= 1;
                match run.1 {
                    0 => kept.push(b),
                    1 => far.push(b),
                    _ => b.give(),
                }
            }
            std::thread::scope(|s| {
                s.spawn(|| far.into_iter().for_each(Live::give));
            });
            live = kept;
            cut();
            let again = cut();
            assert!(
                again <= 64 * PAGE,
                "{size} round {round}: a second cut took {again}"
            );
            live.iter().for_each(Live::check);
            // between the first and the last used block of a run: pages no used block touches
            let mut last = 0;
            for b in &live {
                let (from, to) = (last / PAGE + 1, b.0 / PAGE);
                if last >> 16 == b.0 >> 16 && from < to {
                    between += (from..to).filter(|&p| resident(p * PAGE) == 0).count();
                }
                last = b.0 + size - 1;
            }
        }
        assert!(
            between > 24,
            "{size}: {between} pages between used blocks went"
        );
        live.drain(..).for_each(Live::give);
    }
}
