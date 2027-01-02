use super::*;
use crate::graph::NodeOps;

/// The aggregate's input again: none of `id`'s rows.
pub(super) fn reread<'p>(
    b: &mut Builder<'p, '_>,
    id: i32,
    slot: u8,
    cols: &'p NodeList<'p>,
) -> Open<'p> {
    let mut e = crate::ops::shared::breaker::emit(b, id, slot);
    crate::ops::project(&mut e, cols);
    e.node_ops.push(NodeOps {
        node_id: id,
        first_op: 0,
        producer_top: true,
    });
    e
}
