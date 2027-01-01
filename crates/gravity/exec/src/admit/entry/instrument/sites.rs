//! The sites EXPLAIN ANALYZE counts.

/// lowerv4 `Ctr::Again`.
const AGAIN: u8 = 42;

pub(super) fn walks_again(p: &gravity_program::Program, i: usize) -> bool {
    p.instr.iter().filter(|c| c.1 == AGAIN).any(|c| {
        p.pipelines
            .get(c.0 as usize)
            .is_some_and(|q| q.driving_site == i as i16)
    })
}

pub(super) fn both(
    a: gravity_hosts::instr::Counts,
    b: gravity_hosts::instr::Counts,
) -> gravity_hosts::instr::Counts {
    core::array::from_fn(|i| a[i] + b[i])
}
