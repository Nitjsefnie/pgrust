/// Tried first: ids only grow, so hashes alone write every page in time.
const HOME: usize = 128;
const HOME_PROBES: usize = 8;
/// Then a begin spills.
const PROBES: usize = 16;

/// The cells of a table of `n` to try for hash `h`.
#[inline]
pub(super) fn probes(h: usize, n: usize) -> impl Iterator<Item = usize> {
    let home = (0..HOME_PROBES).map(move |i| h.wrapping_add(i) % HOME);
    home.chain((0..PROBES).map(move |i| HOME + h.wrapping_add(i) % (n - HOME)))
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::HOME;
    use crate::{statement_begin, statement_end, Kind};

    #[test]
    fn owners_begun_in_turn_take_the_first_cells_again() {
        let _unbound = crate::unbound_shared();
        super::super::tests::on(3934, |a| {
            statement_begin();
            let st = context().0;
            let cell = |o: Owner| locate(o).0;
            for _ in 0..3 * HOME {
                let portal = new_owner_id();
                portal_begin(portal);
                let op = op_begin(st, Kind::Sort as u32, 0);
                assert!((PORTAL_AT..PORTAL_AT + HOME)
                    .contains(&cell(Owner::Portal { acct: a, portal })));
                assert!((OP_AT..OP_AT + HOME).contains(&cell(op)));
                op_end(op);
                let _ = portal_end(a, portal);
            }
            let ops: Vec<Owner> = (0..2 * HOME)
                .map(|_| op_begin(st, Kind::Sort as u32, 0))
                .collect();
            let own = |&o: &Owner| matches!(o, Owner::Op { .. }) && is_op(cell(o));
            assert!(ops.iter().all(own), "each has a cell of its own");
            ops.into_iter().for_each(op_end);
            statement_end();
        });
    }
}
