//! A pooled thread between two tasks.

use pgsync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

/// A pooled thread's wait for its next task (`idle`: at most so long): one that has waited `CUT_AFTER` keeps only the
/// pages it uses (`pagepool::thread_started`), since a task can leave a run of each size class touched whole. It cuts
/// again each time its wait has doubled: what its task made for another thread is freed by that one, maybe much later.
pub(crate) fn recv_idle<T>(
    rx: &Receiver<T>,
    idle: Option<Duration>,
) -> Result<T, RecvTimeoutError> {
    const CUT_AFTER: Duration = Duration::from_secs(1);
    let (mut waited, mut next) = (Duration::ZERO, CUT_AFTER);
    loop {
        let step = idle.map_or(next, |d| next.min(d - waited));
        match rx.recv_timeout(step) {
            Err(RecvTimeoutError::Timeout) if idle != Some(waited + step) => {}
            done => return done,
        }
        pagepool::thread_started();
        waited += step;
        next = waited;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A pooled thread's wait hands over a task that comes before the cut and one that comes after it, bounded or not, and
    /// ends at its bound or when the pool lets go.
    #[test]
    fn a_pooled_wait_takes_tasks_on_both_sides_of_the_cut() {
        use pgsync::mpsc::RecvTimeoutError::{Disconnected, Timeout};
        for idle in [None, Some(Duration::from_secs(60))] {
            let (tx, rx) = pgsync::mpsc::channel();
            tx.send(1).unwrap();
            assert_eq!(recv_idle(&rx, idle), Ok(1));
            let late = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(1300));
                tx.send(2).unwrap();
            });
            assert_eq!(recv_idle(&rx, idle), Ok(2));
            late.join().unwrap();
            assert_eq!(recv_idle(&rx, idle), Err(Disconnected));
        }
        let (_tx, rx) = pgsync::mpsc::channel::<i32>();
        for ms in [20, 1100] {
            let start = std::time::Instant::now();
            assert_eq!(
                recv_idle(&rx, Some(Duration::from_millis(ms))),
                Err(Timeout)
            );
            assert!(start.elapsed() >= Duration::from_millis(ms));
        }
    }
}
