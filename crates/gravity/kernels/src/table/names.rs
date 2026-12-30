//! The groups of a count of distinct values under small numbers (lowerv4 ops/group/names.rs), in one table its workers
//! share. An entry is `[tag, key words.., representatives..]` and never moves; its tag (the hash, bit 0 set) comes last.
use core::sync::atomic::{AtomicU64, Ordering};

use gravity_abi::{status::ERROR, Ctx};

pub const NAMES_BITS: u32 = 12;
/// Past it the probes grow long.
pub const NAMES_MAX: u64 = 3 << (NAMES_BITS - 2);
/// The inserts' lock and the groups held, before the entries.
pub const NAMES_HDR: usize = 8;

pub const fn names_stride(words: usize) -> usize {
    1 + words
}

pub const fn names_words(stride: usize) -> usize {
    NAMES_HDR + (stride << NAMES_BITS)
}

/// # Safety
/// `table` is live, of `stride`, and gave `number`.
pub unsafe fn named(table: u64, stride: usize, number: usize) -> *const u64 {
    (table as *const u64).add(NAMES_HDR + number * stride + 1)
}

crate::contract::host! {
    /// The number of the entry at `at`, `keys` of its words the key's. One past `NAMES_MAX` ends the run.
    #[guard(ERROR)]
    pub unsafe fn group_number(_ctx: *mut Ctx, table: u64, at: *const u64, keys: u64, stride: u64) -> i64 {
        let (table, keys, stride) = (table as *const AtomicU64, keys as usize, stride as usize);
        let word = |i: usize| &*table.add(i);
        let tag = *at;
        let mut n = (tag >> (64 - NAMES_BITS)) as usize;
        loop {
            let entry = NAMES_HDR + n * stride;
            let mut held = word(entry).load(Ordering::Acquire);
            if held == 0 {
                while word(0).compare_exchange_weak(0, 1, Ordering::Acquire, Ordering::Relaxed).is_err() {
                    core::hint::spin_loop();
                }
                held = word(entry).load(Ordering::Relaxed);
                let groups = word(1).load(Ordering::Relaxed);
                if held == 0 && groups < NAMES_MAX {
                    for i in 1..stride {
                        word(entry + i).store(*at.add(i), Ordering::Relaxed);
                    }
                    word(1).store(groups + 1, Ordering::Relaxed);
                    word(entry).store(tag, Ordering::Release);
                }
                word(0).store(0, Ordering::Release);
                if held == 0 {
                    return if groups < NAMES_MAX { n as i64 } else { full() };
                }
            }
            if held == tag && (1..=keys).all(|i| word(entry + i).load(Ordering::Relaxed) == *at.add(i)) {
                return n as i64;
            }
            n = (n + 1) & ((1 << NAMES_BITS) - 1);
        }
    }
}

#[cold]
fn full() -> i64 {
    use gravity_abi::status::{raise, raised};
    let e = gravity_fn::PgError::error(gravity_abi::status::TOO_MANY_GROUPS);
    gravity_fn::stash_error(Box::new(e)); // alloc: Cold
    raised(raise::bit(raise::HOST))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(table: &[AtomicU64], tag: u64, key: u64, rep: u64) -> i64 {
        let at = [tag | 1, key, rep];
        // SAFETY: a table of stride 3
        unsafe {
            group_number(
                core::ptr::null_mut(),
                table.as_ptr() as u64,
                at.as_ptr(),
                1,
                3,
            )
        }
    }

    fn table() -> Vec<AtomicU64> {
        (0..names_words(3)).map(|_| AtomicU64::new(0)).collect()
    }

    #[test]
    fn workers_give_a_group_one_number() {
        let t = table();
        let numbers = |w: u64| -> Vec<i64> {
            (0..1000u64)
                .map(|k| number(&t, (k % 90) << 57, k, w))
                .collect()
        };
        let all: Vec<Vec<i64>> = std::thread::scope(|s| {
            let runs: Vec<_> = (0..4).map(|w| s.spawn(move || numbers(w))).collect();
            runs.into_iter().map(|r| r.join().unwrap()).collect()
        });
        assert!(all.iter().all(|v| *v == all[0]));
        let mut own = all[0].clone();
        own.sort_unstable();
        own.dedup();
        assert_eq!(
            own.len(),
            1000,
            "a number of its own for each key, equal tags included"
        );
        for (k, &n) in all[0].iter().enumerate() {
            // SAFETY: as above
            assert_eq!(
                unsafe { *named(t.as_ptr() as u64, 3, n as usize) },
                k as u64
            );
        }
    }

    #[test]
    fn a_full_table_ends_the_run_and_still_names_its_groups() {
        let t = table();
        let first: Vec<i64> = (0..NAMES_MAX).map(|k| number(&t, k << 50, k, 0)).collect();
        assert!(number(&t, 7, NAMES_MAX, 0) < 0);
        assert_eq!(
            gravity_fn::take_error()
                .map(|e| e.message().to_owned())
                .as_deref(),
            Some(gravity_abi::status::TOO_MANY_GROUPS)
        );
        assert_eq!(number(&t, 5 << 50, 5, 0), first[5]);
    }
}
