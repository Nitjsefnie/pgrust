//! Whether two expressions are one, by their literals.

use types_nodes::Node;

use super::{as_decided, file, Est, EstGuard, LIT_LOST};

/// A decision filed as guards (`args`: the second literal's place and address).
pub fn same_exprs<'p>(a: Node<'p>, b: Node<'p>) -> bool {
    let lits = |n: Node<'p>| {
        let mut v = Vec::new(); // alloc: Cold
        gravity_decompose::expr::walk(n, &mut |x| {
            if x.as_const().is_some() {
                v.push(x); // alloc: Cold
            }
            true
        });
        v
    };
    let (x, y) = (lits(a), lits(b));
    if x.len() == y.len() {
        for (x, y) in x.into_iter().zip(y).filter(|(x, y)| !x.ptr_eq(*y)) {
            let at = |n: Node<'_>| n.as_raw().as_ptr() as usize;
            file(EstGuard {
                pipeline: 0,
                est: Est::Pair,
                lit: LIT_LOST,
                at: at(x),
                decide: as_decided,
                args: [LIT_LOST as u64, at(y) as u64, 0, 0],
                want: types_nodes::equal(x, y) as u64,
            });
        }
    }
    types_nodes::equal(a, b)
}

pub(super) fn place(g: &mut EstGuard, at: impl Fn(usize) -> u32) {
    if g.est == Est::Pair {
        g.args[0] = at(g.args[1] as usize) as u64;
    }
}

pub(super) fn outcome(g: &EstGuard, n: Node<'_>, nodes: &[Node<'_>]) -> Option<u64> {
    nodes
        .get(g.args[0] as usize)
        .map(|&m| types_nodes::equal(n, m) as u64)
}
