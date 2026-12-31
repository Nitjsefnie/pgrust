#![cfg(any(feature = "std", test))]
//! Has the server memory for a deeper recursion?

use super::*;

const FAR: usize = 2 << 30;

pub fn room() -> bool {
    let line = crate::ladder::cancel_line() as usize;
    if line == 0 || line.saturating_sub(gate_projected()) > FAR {
        return true;
    }
    let over = || probe_resident().is_some_and(|read| read > line);
    // no wait and no error here: the next look decides
    if !over() || !may_sleep() {
        return true;
    }
    crate::ladder::block_hand_off();
    let t0 = std::time::Instant::now();
    while over() {
        if interrupt_pending() {
            return true;
        }
        if mempolicy::admit::block_gate_spent(t0.elapsed()) {
            return false;
        }
        std::thread::sleep(mempolicy::admit::BLOCK_GATE_STEP);
    }
    true
}
