//! What a long-lived thread gives back before it waits.

/// A long-lived thread's start is over, or a pooled one has waited a while: each small run it took gives its whole pages
/// past its last used block back to the OS (`idle_tails`'s cut, to its end, with no switch): a start takes a 64 KiB run in
/// most size classes, whole where the pool had it warm, three times what it uses. Later takes back a page at a time.
pub fn thread_started() {
    #[cfg(all(feature = "global", not(target_family = "wasm")))]
    if crate::on() {
        let mut more = crate::small::give_idle_tails(false).1;
        while more {
            more = crate::small::give_idle_tails(true).1;
        }
    }
}

/// The passes of a helper thread's loop, counted before each wait: it gives its free pages back (`thread_started`) at
/// the first, second, fourth, eighth.. pass since it last worked, for what others free of it later, too.
#[derive(Default)]
pub struct Passes(u32);

impl Passes {
    /// Before a wait; `worked`: this pass did more than look. Whether it gave back.
    pub fn waits(&mut self, worked: bool) -> bool {
        self.0 = if worked { 1 } else { self.0.saturating_add(1) };
        let due = self.0.is_power_of_two();
        if due {
            thread_started();
        }
        due
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_loop_gives_back_ever_more_rarely_until_it_works_again() {
        let mut p = super::Passes::default();
        let mut due = |worked| p.waits(worked);
        let given: Vec<u32> = (1..=20).filter(|_| due(false)).collect();
        assert_eq!(given, [1, 2, 4, 8, 16]);
        assert!(due(true) && due(false) && !due(false) && due(false));
    }
}
