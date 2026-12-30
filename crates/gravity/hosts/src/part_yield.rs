//! Column parts no statement uses give their contents back while other statements' memory grows, ahead of `PartIdleS`.
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// Parts with less than this are left to `PartIdleS`; the growth that asks for them.
const LEAST: u64 = 8 << 20;
const GROWTH: u64 = 16 << 20;
/// How long a part is unused before it yields (tenths of a second).
const UNUSED_DS: u32 = 5;

/// The least resident bytes since a statement last used a part.
static BASE: AtomicU64 = AtomicU64::new(u64::MAX);
static ASKED: AtomicBool = AtomicBool::new(false);

/// The memory watchdog's 100 ms tick: asks the idle loop for the unused parts once the server has grown beside them.
pub(crate) fn watch(resident: u64) {
    let held = pgrc_read::partcache::bytes();
    let used = held >= LEAST && pgrc_am::inval::registry().in_use_bytes() > 0;
    if grown(&BASE, held, used, resident) {
        ASKED.store(true, Relaxed);
        memruntime::loops::nudge_idle();
    }
}

fn grown(base: &AtomicU64, held: u64, used: bool, resident: u64) -> bool {
    if held < LEAST || used {
        base.store(u64::MAX, Relaxed);
        return false;
    }
    resident >= base.fetch_min(resident, Relaxed).saturating_add(GROWTH)
}

/// The idle loop's step after an ask.
pub(crate) fn release() {
    static SEEN: pgsync::Mutex<pgrc_read::idle::Seen> =
        pgsync::Mutex::new(pgrc_read::idle::Seen::new());
    if !ASKED.swap(false, Relaxed) {
        return;
    }
    let (now, mut seen) = (
        (pg_clock::mono_ns() / 100_000_000) as u32,
        pgsync::lock(&SEEN),
    );
    if pgrc_am::inval::registry().trim_idle(&mut seen, now, UNUSED_DS) > 0 {
        mcx::give_back_caches();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_growth_beside_unused_parts_asks_for_them() {
        const M: u64 = 1 << 20;
        let base = AtomicU64::new(u64::MAX);
        let at = |used, mib| grown(&base, 90 * M, used, mib * M);
        assert!(!at(true, 300), "in use");
        assert!(!at(false, 270) && !at(false, 285), "15 MiB more");
        assert!(at(false, 286));
        assert!(!at(true, 400) && !at(false, 400), "used meanwhile");
        assert!(!at(false, 250) && at(false, 266), "from the least on");
        assert!(!grown(&base, 7 * M, false, 900 * M), "too little to give");
    }
}
