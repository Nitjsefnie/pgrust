//! A waiting thread's cut: what its small runs keep and do not use goes back.

use super::*;

/// Card 10, a session's idle release: first every run whose blocks are all home, freed by other threads too, goes back to
/// the pool (`trim`); then each run this thread owns with blocks out (current and partial; a full run has no free block)
/// gives its pages past its last used block back to the OS, class by class. Before each run after the
/// first, past `TAIL_BUDGET_NS` the cut stops; `resume` goes on from the run it stopped at, else a cut starts at the first
/// class. A tail in a superpage still PMD-mapped waits for the purger to split its folio (`purger::ask_split`): the pass
/// then runs again from the first class, up to `TAIL_AGAIN` times. The resident bytes given back, and whether runs are
/// left (the caller's idle timer comes back).
pub(crate) fn give_idle_tails(resume: bool) -> (usize, bool) {
    let h = heap();
    if h.state.get() != LIVE {
        return (0, false);
    }
    let t0 = pg_clock::mono_ns();
    let budget = TAIL_BUDGET_NS.load(Relaxed);
    let (c0, skip) = if resume { h.tail_at.get() } else { (0, 0) };
    if resume {
        flush_all_pending(h);
    } else {
        // a run filled here and freed by another thread waits on the full list, which the walk below leaves out
        trim();
        h.tail_again.set(0);
    }
    let (mut bytes, mut stop, mut cuts, mut deferred) =
        (0, None, 0u32, resume && h.tail_deferred.get());
    // SAFETY: this heap's runs, on their owner thread; the partial lists are circular.
    unsafe {
        'classes: for c in c0 as usize..NCLS {
            let (cur, first) = (h.cur[c].get(), h.partial[c].get());
            // the class's current run, then its partial ring; `i` counts the runs of the walk (those of the first class
            // the last cut passed are not cut again)
            let (mut r, mut ring) = if cur != empty() {
                (cur, false)
            } else {
                (first, true)
            };
            let mut i = 0u32;
            while !r.is_null() {
                if c != c0 as usize || i >= skip {
                    if cuts > 0 && pg_clock::mono_ns().saturating_sub(t0) > budget {
                        stop = Some((c as u8, i));
                        break 'classes;
                    }
                    let (b, d) = cut_tail(r);
                    (bytes, deferred, cuts) = (bytes + b, deferred | d, cuts + 1);
                }
                i += 1;
                if !ring {
                    (r, ring) = (first, true);
                    continue;
                }
                r = (*r).next as *mut Run;
                if r == first {
                    break;
                }
            }
        }
    }
    h.tail_at.set(stop.unwrap_or((0, 0)));
    h.tail_deferred.set(stop.is_some() && deferred);
    // a whole pass that left tails to the purger's split runs again (a timer slice on), a bounded number of times
    let again = stop.is_none() && deferred && h.tail_again.get() < TAIL_AGAIN;
    if again {
        h.tail_again.set(h.tail_again.get() + 1);
    }
    let ns = pg_clock::mono_ns().saturating_sub(t0);
    TAIL_CALLS.fetch_add(1, Relaxed);
    TAIL_NS.fetch_add(ns, Relaxed);
    TAIL_MAX_NS.fetch_max(ns, Relaxed);
    TAIL_HIST[((u64::BITS - (ns >> 10).leading_zeros()) as usize).min(TAIL_BINS - 1)]
        .fetch_add(1, Relaxed);
    if stop.is_some() {
        TAIL_STOPS.fetch_add(1, Relaxed);
    }
    (bytes, stop.is_some() || again)
}

const PAGE: usize = 4096;

/// The set bits of `m`.
fn ones(m: u16) -> impl Iterator<Item = usize> {
    (0..RUN / PAGE).filter(move |k| m >> k & 1 == 1)
}

/// The blocks of `size` that start in page `k` of a run, never its first page.
fn starts(k: usize, size: usize) -> core::ops::Range<usize> {
    (k * PAGE - HDR).div_ceil(size)..((k + 1) * PAGE - HDR).div_ceil(size)
}

/// The blocks that start in the pages `m` back on the free list.
unsafe fn relink(r: *mut Run, m: u16) {
    // SAFETY: the caller's: our run, those blocks free and on no list.
    unsafe {
        let size = (*r).size as usize;
        for i in ones(m).flat_map(|k| starts(k, size)) {
            let b = r as usize + HDR + i * size;
            *(b as *mut usize) = (*r).free;
            (*r).free = b;
        }
    }
}

/// The lowest page a cut gave back between used blocks takes blocks again.
pub(super) unsafe fn fill_hole(r: *mut Run) {
    // SAFETY: our run; the blocks of its given pages are free and on no list.
    unsafe {
        let m = (*r).holes;
        (*r).holes = m & (m - 1);
        relink(r, m & m.wrapping_neg());
    }
}

/// Run `r`'s whole pages past its last used block back (`os::age_release`: a range with no page mapped goes with no
/// call). The free blocks there leave the free list and `bump` comes back to the first block past the kept pages, the
/// run lazy from here, so `extend` links them again a page at a time. A partial run keeps a free block (`find` takes one
/// from it). So do the whole pages between used blocks no used one touches (`Run::holes`). With D4760's split on, a range still PMD-mapped is left for a later call once the purger has split its folio
/// (MADV_COLD, ~0.1-1 ms, not on a session's thread), and one with no PMD mapping goes with no split call. The resident
/// bytes given back, and whether the range was left for the purger's split.
/// # Safety
/// A run of this thread's heap, on its owner thread.
pub(super) unsafe fn cut_tail(r: *mut Run) -> (usize, bool) {
    // SAFETY: the caller's: our run; its free blocks and the bytes past `bump` are no one's.
    unsafe {
        collect(r);
        if (*r).used == 0 || !crate::owns(r as *const u8) {
            return (0, false);
        }
        let (base, size) = (r as usize, (*r).size as usize);
        let linked = ((*r).bump as usize - HDR) / size;
        let mut free = [0u64; (RUN - HDR) / 8 / 64 + 1];
        let mut b = (*r).free;
        while b != 0 {
            let i = (b - base - HDR) / size;
            free[i / 64] |= 1 << (i % 64);
            b = *(b as *const usize);
        }
        let given = (*r).holes;
        for i in ones(given).flat_map(|k| starts(k, size)) {
            free[i / 64] |= 1 << (i % 64);
        }
        let mut last = linked;
        while last > 0 && free[(last - 1) / 64] & (1 << ((last - 1) % 64)) != 0 {
            last -= 1;
        }
        let keep = (HDR + last * size).next_multiple_of(PAGE);
        // the pages before `keep` that hold a used block, or the run's header
        let mut used = 1u16;
        for i in (0..last).filter(|i| free[i / 64] & (1 << (i % 64)) == 0) {
            let at = HDR + i * size;
            used |= 1 << (at / PAGE) | 1 << ((at + size - 1) / PAGE);
        }
        let before = ((1u32 << (keep / PAGE)) - 1) as u16;
        let (given, holes) = (given & before, !used & before);
        if keep >= RUN && holes == given {
            return (0, false);
        }
        let out = (keep - HDR).div_ceil(size);
        let mut head = 0usize;
        let mut tail: *mut usize = &raw mut head;
        let mut b = (*r).free;
        while b != 0 {
            let next = *(b as *const usize);
            if (b - base - HDR) / size < out && holes >> ((b - base) / PAGE) & 1 == 0 {
                *tail = b;
                tail = b as *mut usize;
            }
            b = next;
        }
        *tail = 0;
        (*r).free = head;
        (*r).bump = ((HDR + out * size) as u32).min((*r).bump);
        (*r).lazy = true;
        (*r).holes = holes;
        // D4760's split, where on: by the purger for a range still PMD-mapped, none where no page of it is
        let huge = if crate::thp_partial() >= crate::THP_SPLIT {
            crate::present::huge_in(base, RUN)
        } else {
            Some(false)
        };
        let deferred = huge == Some(true) && crate::purger::ask_split(base);
        let mut gone = 0;
        if deferred {
            // the next cut finds the pages between used blocks again
            (*r).holes = given;
            relink(r, holes & !given);
        } else {
            // a block that starts before a given page and ends in it was taken since
            relink(r, given & !holes);
            let tail = (keep < RUN).then_some((keep, RUN - keep));
            for (at, len) in ones(holes & !given).map(|k| (k * PAGE, PAGE)).chain(tail) {
                gone +=
                    crate::os::age_release_with(base + at, len, huge != Some(false)).unwrap_or(0);
            }
        }
        if deferred {
            TAIL_DEFERS.fetch_add(1, Relaxed);
        }
        if (*r).free == 0 && (*r).state == PARTIAL {
            extend(r);
        }
        if gone > 0 {
            TAIL_RUNS.fetch_add(1, Relaxed);
            TAIL_BYTES.fetch_add(gone as u64, Relaxed);
            crate::stats::RELEASES.fetch_add(1, Relaxed);
            crate::stats::RELEASED_BYTES.fetch_add(gone as u64, Relaxed);
            // pppress (present's overshoot fix): a tail of a run this thread owns, not free in the present sweep
            crate::stats::RELEASED_LIVE.fetch_add(gone as u64, Relaxed);
        }
        (gone, deferred)
    }
}
