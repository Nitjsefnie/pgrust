//! The counters of an inner that an EXPLAIN ANALYZE reads.
use super::*;

/// Union arms `arms`, which pipeline `k` pulls inside its own function: their nodes but `k`'s `own`, at their boundaries.
pub(crate) fn plan_arms(
    gx: &crate::graph::Gx<'_, '_>,
    k: usize,
    arms: &[usize],
    own: &[(i32, u16, bool)],
) {
    use crate::frame::instr;
    for &kf in arms {
        let fp = &gx.pipelines()[kf];
        let body = &fp.ops[..fp.ops.len().saturating_sub(1)];
        let nodes = fp.node_ops.iter();
        let es = nodes
            .filter(|n| !own.iter().any(|e| e.0 == n.node_id))
            .map(|n| (n.node_id, n.first_op, n.producer_top))
            .collect_in(gx.mcx);
        if body.iter().any(|op| matches!(op, Op::Gate(_))) {
            instr::uncounted(es.iter().map(|e| e.0));
            continue;
        }
        let lead = body.iter().take_while(|op| matches!(op, Op::Filter(_)));
        instr::plan_inner(instr::arm_key(kf), k, &es[..], body.len(), lead.count());
    }
}

/// What EXPLAIN ANALYZE counts of an inner: its nodes at its boundaries, loops at each re-open, a union's arms as each opens.
pub(super) fn instr_plan<'g>(
    gx: &crate::graph::Gx<'g, '_>,
    k: usize,
    ik: usize,
    union: Option<&(usize, u8, Vec<usize>)>,
    split: Option<usize>,
) -> PgVec<'g, i32> {
    use crate::frame::instr;
    let mcx = gx.mcx;
    if !instr::on() {
        return PgVec::new_in(mcx);
    }
    let ip = &gx.pipelines()[ik];
    let entries = ip
        .node_ops
        .iter()
        .map(|n| (n.node_id, n.first_op, n.producer_top))
        .collect_in(mcx);
    let arms: &[usize] = match union {
        Some(u) => &u.2,
        None => &[],
    };
    let spool =
        matches!(ip.source, Source::Breaker { .. }) && gx.source_kind(ik) == KindId::NestSpool;
    // a synthetic Materialize has no plan node: the node it stands for is rescanned per outer row
    if let (true, Source::Breaker { slot }, Some(&(t, _, _))) = (spool, &ip.source, entries.first())
    {
        let fill = gx.life_of(ik, *slot).map(|l| &gx.pipelines()[l.0 as usize]);
        if fill.is_some_and(|f| f.node_ops.iter().any(|n| n.node_id == t && !n.producer_top)) {
            instr::reader_owned(t);
        }
    }
    let lead = ip
        .ops
        .iter()
        .take_while(|op| matches!(op, Op::Filter(_)))
        .count();
    // a one-time gate is no step
    let gates = ip
        .ops
        .iter()
        .enumerate()
        .filter(|(_, op)| matches!(op, Op::Gate(_)))
        .map(|(i, _)| i)
        .collect_in(mcx);
    let step_of = |op: u16| op - gates.iter().filter(|&&g| g < op as usize).count() as u16;
    let by_step = entries
        .iter()
        .map(|&(n, op, top)| (n, step_of(op), top))
        .collect_in(mcx);
    instr::plan_inner(ik, k, &by_step[..], ip.ops.len() - gates.len(), lead);
    plan_arms(gx, ik, arms, &entries);
    let Some(split) = split else {
        return PgVec::new_in(mcx);
    };
    let owner = entries
        .iter()
        .rposition(|e| e.1 as usize <= split)
        .unwrap_or(0);
    entries[..owner].iter().map(|e| e.0).collect_in(mcx)
}
