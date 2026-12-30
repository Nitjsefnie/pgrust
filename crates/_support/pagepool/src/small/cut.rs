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
