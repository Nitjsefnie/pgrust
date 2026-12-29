//! Door 1 of a small block.
use super::*;

/// [`door_heap`] and [`door_round`] of one small block.
#[inline(always)]
pub fn door_block(delta: isize, round: isize) {
    DOOR.with(|d| {
        let (p, r) = (
            d.pending.get().wrapping_add(delta as i64),
            d.round.get().wrapping_add(round as i64),
        );
        let within = |v: i64, step: i64| (v.wrapping_add(step - 1) as u64) < 2 * step as u64 - 1;
        if within(p, DOOR_FOLD_BYTES) && within(r, ROUND_FOLD_BYTES) && d.exit_armed.get() {
            d.pending.set(p);
            d.round.set(r);
        } else {
            door_block_fold(delta, round);
        }
    })
}

#[cold]
#[inline(never)]
fn door_block_fold(delta: isize, round: isize) {
    door_heap(delta);
    door_round(round);
}
