//! What each write beside the program's own used: they can share a pipeline and its counters.
use core::cell::RefCell;

use crate::entry::record::{bufs_delta, Bufs};

struct Watched {
    probe: fn() -> Bufs,
    by: Vec<(u32, Bufs)>,
}

std::thread_local! {
    static WATCH: RefCell<Option<Watched>> = const { RefCell::new(None) };
}

/// Counts this thread's writes.
pub struct Watch(Option<Watched>);

impl Watch {
    /// Adds to `by`, each write's counters by its site.
    pub fn new(probe: fn() -> Bufs, by: Vec<(u32, Bufs)>) -> Watch {
        Watch(WATCH.replace(Some(Watched { probe, by })))
    }

    pub fn done(self) -> Vec<(u32, Bufs)> {
        WATCH.take().map_or_else(Vec::new, |w| w.by) // alloc: Exec
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        WATCH.set(self.0.take());
    }
}

/// Counts `run` for the write at `site`, with what its triggers run.
pub(super) fn counted<R>(site: u32, run: impl FnOnce() -> R) -> R {
    let Some(mut w) = WATCH.take() else {
        return run();
    };
    let before = (w.probe)();
    let r = run();
    let used = bufs_delta(&(w.probe)(), &before);
    match w.by.iter_mut().find(|(s, _)| *s == site) {
        Some((_, sum)) => sum.iter_mut().zip(used).for_each(|(a, b)| *a += b),
        None => w.by.push((site, used)), // alloc: Exec
    }
    WATCH.set(Some(w));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    std::thread_local! {
        static NOW: core::cell::Cell<i64> = const { core::cell::Cell::new(0) };
    }

    fn log(n: i64) {
        NOW.set(NOW.get() + n);
    }

    #[test]
    fn each_write_has_what_it_used_and_what_ran_inside_it() {
        let w = Watch::new(|| [NOW.get(); 14], Vec::default());
        log(100);
        counted(3, || log(1));
        counted(5, || {
            log(10);
            counted(3, || log(20));
        });
        counted(3, || log(2));
        let by = w.done();
        assert_eq!(by, [(3, [3; 14]), (5, [30; 14])]);
        counted(3, || log(1));
        let again = Watch::new(|| [NOW.get(); 14], by).done();
        assert_eq!(again, [(3, [3; 14]), (5, [30; 14])]);
    }
}
