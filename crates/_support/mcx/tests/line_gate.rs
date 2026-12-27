//! governor.rs `line_gate`: with the memory ladder off, a statement that crosses the watchdog's cancel line between two
//! samples checks itself: no watchdog runs here but the stand-in a test starts, and the "memory" is a figure the probe
//! returns.
#![cfg(feature = "std")]

use std::alloc::Layout;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use mcx::{governor, MemoryContext};
use mempolicy::consts::{set, K};

const MIB: usize = 1 << 20;
const LIMIT: usize = 1000 * MIB;
const LINE: usize = 900 * MIB;
/// What the process holds beside the contexts of the test.
static OTHER: AtomicUsize = AtomicUsize::new(0);
static READS: AtomicUsize = AtomicUsize::new(0);
/// The tests share the governor's published figures.
static ONE: Mutex<()> = Mutex::new(());

fn resident() -> Option<usize> {
    READS.fetch_add(1, SeqCst);
    Some(OTHER.load(SeqCst) + mcx::global_footprint::bytes())
}

/// The watchdog's sample, as memruntime publishes it with the ladder and the bar off.
fn sample() {
    let fp = mcx::global_footprint::bytes();
    governor::publish(0, 0, fp);
    governor::publish_line(LINE);
    governor::publish_gate(resident().unwrap(), fp);
}

fn start(other: usize) -> std::sync::MutexGuard<'static, ()> {
    let g = ONE.lock().unwrap_or_else(|e| e.into_inner());
    OTHER.store(other, SeqCst);
    governor::set_resident_probe(resident);
    governor::publish_limit(LIMIT);
    set(K::CancelLandingMs, 300);
    sample();
    governor::statement_start(0, true);
    governor::arm(true);
    g
}

fn end() {
    governor::statement_end();
    governor::arm(false);
    governor::publish_line(0);
    governor::publish_gate(0, mcx::global_footprint::bytes());
    let _ = governor::take_asked();
}

/// A block of `n` bytes: false when it was refused with 53200.
fn block(ctx: &MemoryContext, n: usize) -> bool {
    match catch_unwind(AssertUnwindSafe(|| ctx.mcx().alloc_uninit_bytes(Layout::from_size_align(n, 8).unwrap()))) {
        Ok(r) => r.is_ok(),
        Err(p) => {
            let e = p.downcast::<Box<types_error::PgError>>().expect("a PgError");
            assert_eq!(e.sqlstate(), types_error::ERRCODE_OUT_OF_MEMORY);
            false
        }
    }
}

/// The stand-in watchdog: once waked it cancels the largest statement, sample after sample while past the line.
fn watchdog<R>(f: impl FnOnce() -> R) -> R {
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            let mut awake = false;
            while !stop.load(SeqCst) {
                awake = (awake || memledger::arena::take_ladder_due()) && resident().unwrap() >= LINE;
                if awake {
                    let _ = governor::try_cancel_largest_victim(90, 32 * MIB);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let r = catch_unwind(AssertUnwindSafe(f));
        stop.store(true, SeqCst);
        r.unwrap_or_else(|p| std::panic::resume_unwind(p))
    })
}

#[test]
fn a_statement_that_crosses_the_line_between_two_samples_is_canceled_under_the_limit() {
    let _g = start(100 * MIB);
    let ctx = MemoryContext::new("grower");
    let grown = watchdog(|| (0..2000).take_while(|_| block(&ctx, MIB)).count());
    drop(ctx);
    end();
    assert!((790..900).contains(&grown), "canceled after {grown} MiB beside 100 of a 1000 MiB limit");
}

/// Eight statements fill memory at once in blocks just under the large size: those the others took and have not counted yet
/// find their room between the line and the limit, however late the watchdog answers.
#[test]
fn statements_that_grow_together_wait_at_the_line() {
    let _g = start(100 * MIB);
    let (peak, together) = (AtomicUsize::new(0), std::sync::Barrier::new(8));
    watchdog(|| {
        std::thread::scope(|s| {
            for i in 0..8 {
                let (peak, together) = (&peak, &together);
                s.spawn(move || {
                    governor::register(50 + i, 7050 + i as i32);
                    governor::statement_start(0, true);
                    governor::arm(true);
                    let ctx = MemoryContext::new("one of eight");
                    // none is a small session any more
                    assert!((0..3).all(|_| block(&ctx, 12 * MIB)));
                    together.wait();
                    for _ in 0..100 {
                        if !block(&ctx, 12 * MIB) {
                            break;
                        }
                        peak.fetch_max(resident().unwrap(), SeqCst);
                    }
                    governor::arm(false);
                    drop(ctx);
                    governor::statement_end();
                });
            }
        })
    });
    end();
    let peak = peak.load(SeqCst) / MIB;
    assert!((900..1000).contains(&peak), "{peak} of 1000 MiB");
}

#[test]
fn a_large_block_that_does_not_fit_is_refused_and_one_that_fits_is_not() {
    let _g = start(300 * MIB);
    let ctx = MemoryContext::new("large");
    assert!(block(&ctx, 400 * MIB), "700 of 1000 MiB");
    assert!(!block(&ctx, 400 * MIB), "1100 of 1000 MiB");
    assert_eq!(governor::take_asked(), 400 * MIB, "the watchdog was asked to make room");
    governor::arm(true);
    assert!(!governor::large_fits(400 * MIB) && governor::large_fits(200 * MIB), "a take of the global allocator is weighed alike");
    end();
}

/// The global allocator's memory grew since the sample: the contexts' limit does not show it, a large block asks anew.
#[test]
fn a_large_block_is_weighed_by_the_memory_as_it_is_not_as_sampled() {
    let _g = start(300 * MIB);
    OTHER.store(800 * MIB, SeqCst);
    let ctx = MemoryContext::new("stale");
    assert!(!block(&ctx, 300 * MIB), "1100 of 1000 MiB");
    end();
}

#[test]
fn a_small_session_goes_on_in_a_full_server_without_a_wait() {
    let _g = start(990 * MIB);
    let ctx = MemoryContext::new("small");
    let t = Instant::now();
    let reads = READS.load(SeqCst);
    assert!((0..20).all(|_| block(&ctx, MIB)));
    assert!(t.elapsed() < Duration::from_millis(200), "{:?}", t.elapsed());
    assert_eq!(READS.load(SeqCst), reads, "no read of the memory");
    end();
}

#[test]
fn a_wait_nobody_relieves_ends_and_is_not_repeated() {
    let _g = start(980 * MIB);
    let ctx = MemoryContext::new("bystander");
    let t = Instant::now();
    assert!((0..100).all(|_| block(&ctx, MIB)), "taken: what fills the server is not this one's");
    assert!(t.elapsed() < Duration::from_millis(900), "{:?}", t.elapsed());
    end();
}

#[test]
fn under_the_line_no_block_reads_the_memory() {
    let _g = start(100 * MIB);
    let ctx = MemoryContext::new("plain");
    let reads = READS.load(SeqCst);
    assert!((0..500).all(|_| block(&ctx, MIB)));
    assert_eq!(READS.load(SeqCst), reads);
    end();
}
