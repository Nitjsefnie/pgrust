//! The key Sort over a grouped DISTINCT's emit.
use super::*;

/// D530 (b): the order a sorted GroupAggregate's input carried (its Sort's, an incremental Sort's or a Gather Merge's
/// keys), over the group's output: the leading input keys are the group keys, each a column of the target list, in the
/// input's operator, collation and NULL placement, so the groups come out as the GroupAggregate's did. The Sort's own
/// list reads each output column, as a planner Sort's does. An input of another order (an index, a merge join), a group
/// key the target list does not carry, or a leading input key that is not a group key: the emit as it is (keyed/pairs.rs
/// `order_read` refuses the group by name).
pub(super) fn key_sort<'p>(
    b: &mut Builder<'p, '_>,
    a: &'p Agg<'p>,
    emit: Open<'p>,
    tlist: &'p NodeList<'p>,
    id: i32,
) -> Result<Open<'p>, Refusal> {
    use crate::ops::shared::sort::{SortDesc, SortForm, SortKey};
    let k = Kind::Sort;
    let Some(alloc) = b.alloc else {
        return Ok(emit);
    };
    let input = a.plan.lefttree;
    let spec = input.and_then(|n| {
        n.as_sort()
            .or_else(|| n.as_incremental_sort().map(|i| &i.sort))
            .map(|s| {
                (
                    s.numCols,
                    s.sortColIdx,
                    s.sortOperators,
                    s.collations,
                    s.nullsFirst,
                )
            })
    });
    let spec = spec.or_else(|| {
        input.and_then(|n| n.as_gather_merge()).map(|g| {
            (
                g.numCols,
                g.sortColIdx,
                g.sortOperators,
                g.collations,
                g.nullsFirst,
            )
        })
    });
    let Some((ncols, cols, ops, colls, nulls)) = spec else {
        return Ok(emit);
    };
    let grp = &a.grpColIdx[..(a.numCols.max(0) as usize).min(a.grpColIdx.len())];
    let n = (ncols.max(0) as usize)
        .min(cols.len())
        .min(ops.len())
        .min(nulls.len());
    if grp.is_empty() || n < grp.len() {
        return Ok(emit);
    }
    let oom = |_| {
        Refusal::shape(
            k,
            id,
            "the grouped DISTINCT key Sort: out of memory synthesizing its target list",
        )
    };
    let mut keys = ArenaVec::new_in(b.arena);
    for i in 0..grp.len() {
        let c = cols[i];
        let is_key = |n: &Node<'p>| {
            n.as_target_entry()
                .and_then(|t| t.expr.as_var())
                .is_some_and(|v| v.varno == OUTER_VAR && v.varattno == c && v.varlevelsup == 0)
        };
        let (true, Some(j)) = (grp.contains(&c), tlist.iter().position(|n| is_key(&n))) else {
            return Ok(emit);
        };
        let te = tlist.nth(j).as_target_entry().expect("a key entry");
        let typid = crate::catalog::expr_type::type_of(te.expr).ok_or(Refusal::shape(
            k,
            id,
            "a group key of unknown type",
        ))?;
        let desc = b
            .facts
            .key(crate::catalog::KeyReq::sort(ops[i]))
            .and_then(crate::catalog::KeyOrder::dir)
            .ok_or(Refusal::shape(
                k,
                id,
                "a sort operator outside the direction table",
            ))?;
        keys.push(SortKey::of_type(
            b.facts,
            (j + 1) as i16,
            ops[i],
            desc,
            nulls[i],
            typid,
            crate::ops::shared::sort::key_coll(
                b.facts,
                typid,
                colls.get(i).copied().unwrap_or(0),
                k,
                id,
            )?,
        ));
    }
    let mut out_cols: PgVec<'_, Node<'p>> = mcx::reserved_in(tlist.len(), b.mcx);
    for (j, n) in tlist.iter().enumerate() {
        let te = n.as_target_entry().ok_or(Refusal::shape(
            k,
            id,
            "a target list entry that is not a TargetEntry",
        ))?;
        let typid = crate::catalog::expr_type::type_of(te.expr).ok_or(Refusal::shape(
            k,
            id,
            "an output column of unknown type",
        ))?;
        let var = Node::mk_var(
            alloc,
            OUTER_VAR,
            (j + 1) as i16,
            typid,
            -1,
            crate::catalog::expr_type::collation_of(te.expr),
            0,
        )
        .map_err(oom)?;
        out_cols.push_in(
            Node::mk_target_entry(alloc, var, (j + 1) as i16, te.resname, te.resjunk)
                .map_err(oom)?,
        );
    }
    let list: &'p NodeList<'p> = NodeList::from_slice(alloc, &out_cols[..])
        .and_then(|l| mcx::alloc_leak_in(alloc, l))
        .map_err(oom)?;
    let layout = crate::ops::shared::sort::keys_layout(b.arena, keys.iter().map(|x| x.kind));
    let mut open = emit;
    open.push(Op::Sort(SortDesc {
        keys,
        presorted: 0,
        form: SortForm::Runs,
        tlist: list,
    }));
    let slot = crate::ops::shared::breaker::close(
        b,
        open,
        BreakerKind::Sort,
        layout,
        Budget::Share,
        Spill::Runs,
        k,
        id,
    )?;
    let mut out = crate::ops::shared::breaker::emit(b, id, slot);
    crate::ops::project(&mut out, list);
    Ok(out)
}

/// D530 (b): a full Sort re-orders node `id`'s rows before anything reads their order: the nearest plan node above it on
/// the tree's outer spine, past subquery scans and projections (Result), is a Sort (an incremental Sort reads the order
/// below it). Not on the outer spine: false (the key Sort is then only redundant).
pub(super) fn sorted_above(root: Option<Node<'_>>, id: i32) -> bool {
    let mut n = root;
    let mut sort = false;
    while let Some(node) = n {
        let Some(plan) = node.as_plan() else {
            return false;
        };
        if plan.plan_node_id == id {
            return sort;
        }
        if node.as_sort().is_some() {
            sort = true;
        } else if node.as_subquery_scan().is_none() && node.as_result().is_none() {
            sort = false;
        }
        n = node
            .as_subquery_scan()
            .map_or(plan.lefttree, |sq| sq.subplan);
    }
    false
}
