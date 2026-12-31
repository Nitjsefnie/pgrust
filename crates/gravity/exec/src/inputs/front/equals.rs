//! Which literals are equal: decompose compares expressions, which can differ in them alone.

use super::*;

const BY_PAIRS: usize = 32;

fn value<'p>(n: &Node<'p>) -> Option<(u64, &'p [u8])> {
    n.as_const().map(|k| {
        if k.constbyval {
            (k.constvalue.as_u64(), &[][..])
        } else {
            (0, super::super::raw::image(k).unwrap_or_default())
        }
    })
}

pub(super) fn equals(lits: &[Node<'_>], h: &mut Lane) {
    if lits.len() > BY_PAIRS {
        let mut at: Vec<_> = lits
            .iter()
            .enumerate()
            .map(|(i, n)| (value(n), i))
            .collect(); // alloc: Cold
        at.sort_unstable();
        let mut pairs: Vec<_> = at
            .windows(2)
            .filter(|w| w[0].0 == w[1].0)
            .map(|w| (w[1].1, w[0].1))
            .collect(); // alloc: Cold
        pairs.sort_unstable();
        pairs.into_iter().for_each(|(i, j)| (j, i).hash(h));
        return;
    }
    for i in 1..lits.len() {
        let v = value(&lits[i]);
        if let Some(j) = (0..i).rev().find(|&j| value(&lits[j]) == v) {
            (j, i).hash(h);
        }
    }
}

/// No pass compares this literal with another.
pub(super) fn lone(plan: NodeTag, parent: NodeTag) -> bool {
    use NodeTag::*;
    plan == T_ValuesScan
        || parent == T_TargetEntry
            && matches!(
                plan,
                T_Result
                    | T_IndexScan
                    | T_IndexOnlyScan
                    | T_BitmapHeapScan
                    | T_TidScan
                    | T_ModifyTable
            )
}

#[cfg(test)]
mod tests {
    use super::*;
    use types_nodes::primnodes::Const;

    /// The places of the equal literals alone, not their values, are the key's, by pairs and by the sort alike.
    #[test]
    fn a_shapes_equal_literals_key_by_their_places() {
        let ctx = mcx::MemoryContext::new("equals");
        let key = |n: usize, twins: [(usize, i32); 4]| {
            let lits: Vec<Node<'_>> = (0..n)
                .map(|i| {
                    let v = twins
                        .iter()
                        .find(|t| t.0 == i)
                        .map_or(1000 + i as i32, |t| t.1);
                    let k = Const {
                        consttype: 23,
                        consttypmod: -1,
                        constcollid: 0,
                        constlen: 4,
                        constvalue: datum::Datum::from_i32(v),
                        constisnull: false,
                        constbyval: true,
                        location: -1,
                    };
                    Node::mk(ctx.mcx(), k).unwrap()
                })
                .collect();
            let mut h = Lane::new(0);
            equals(&lits, &mut h);
            h.get()
        };
        for n in [BY_PAIRS, BY_PAIRS + 1] {
            let k = key(n, [(3, 7), (9, 7), (5, 8), (6, 8)]);
            assert_eq!(
                k,
                key(n, [(3, 8), (9, 8), (5, 7), (6, 7)]),
                "{n}: other values"
            );
            assert_ne!(
                k,
                key(n, [(3, 7), (9, 8), (5, 7), (6, 8)]),
                "{n}: other places"
            );
        }
    }
}
