use super::*;

const CUT: usize = 1 << 32;
pub(super) const CUTS: u32 = 32;

/// Untouched since the last sweep: its tail goes.
pub(super) unsafe fn cut_left(r: *mut Run, cuts: &mut u32) {
    // SAFETY: the sweep holds the run.
    unsafe {
        let seen = (*r).used as usize + 1;
        if (*r).cut == seen && *cuts > 0 && tail_on() {
            *cuts -= 1;
            let deferred = cut::cut_tail(r).1;
            (*r).cut = if deferred { seen } else { seen | CUT };
        } else if (*r).cut != seen | CUT {
            (*r).cut = seen;
        }
    }
}

/// Touched bytes less used blocks.
pub(crate) fn thread_retained() -> usize {
    let h = heap();
    if h.state.get() != LIVE {
        return 0;
    }
    // SAFETY: this heap's runs.
    let one = |r: *mut Run| unsafe {
        let touched = if (*r).lazy {
            ((*r).bump as usize).next_multiple_of(4096).min(RUN)
        } else {
            RUN
        };
        let given = (*r).holes.count_ones() as usize * 4096;
        touched.saturating_sub((*r).used as usize * (*r).size as usize + given)
    };
    let list = |head: &Cell<*mut Run>| {
        let (h, mut sum) = (head.get(), 0);
        let mut r = h;
        while !r.is_null() {
            sum += one(r);
            // SAFETY: as above.
            r = unsafe { (*r).next as *mut Run };
            if r == h {
                break;
            }
        }
        sum
    };
    let mut sum = 0;
    for c in 0..NCLS {
        for r in [h.cur[c].get(), h.ccur[c].get()] {
            if r != empty() {
                sum += one(r);
            }
        }
        sum += list(&h.partial[c]) + list(&h.full[c]);
    }
    let s = h.spare.get();
    if !s.is_null() {
        sum += one(s);
    }
    sum
}
