use std::sync::atomic::Ordering;

use super::{GrantPool, Held};

impl GrantPool {
    /// Never refused, and freed by no statement's end.
    pub fn keep(&self, bytes: u64) -> Held {
        self.held.fetch_add(bytes, Ordering::AcqRel);
        self.kept.fetch_add(bytes, Ordering::AcqRel);
        let mut held = Held::pool(bytes);
        held.kept = true;
        held
    }

    pub fn keep_up_to(&self, held: &mut Held, bytes: u64) {
        if held.pool < bytes {
            *held = self.keep(bytes);
        }
    }
}
