//! May a cursor's plan be run again in place of the rows it returned (pquery `settle_cursor`)?
use gravity_expr::Catalog;
use types_nodes::plannodes::PlannedStmt;
use types_nodes::{Node, NodeList, NodeTag as T};

use crate::effects::fx::PlanFx;

/// Does a second run of `pstmt` under its snapshot and parameters return the rows of the first in the same order? A heap
/// or index scan does, at whatever row the first stopped, under a Result, Limit or SubqueryScan, when every expression is
/// IMMUTABLE and built in (`PlanFx::fixed`). A cursor over such a plan keeps no row until it is read backward (pquery
/// `settle_cursor`). An Append and the other table AMs are not judged.
/// `heap`: whether a relation is a heap table.
pub fn rereads<'a>(
    pstmt: &PlannedStmt<'a>,
    cat: &dyn Catalog<'a>,
    heap: &dyn Fn(u32) -> bool,
) -> bool {
    pstmt.rowMarks.is_nil()
        && pstmt.subplans.is_nil()
        && chain_rereads(pstmt, cat, heap, pstmt.planTree)
}

fn chain_rereads<'a>(
    pstmt: &PlannedStmt<'a>,
    cat: &dyn Catalog<'a>,
    heap: &dyn Fn(u32) -> bool,
    node: Option<Node<'a>>,
) -> bool {
    crate::stack_check();
    let Some(node) = node else { return false };
    let Some(plan) = node.as_plan() else {
        return false;
    };
    let f = |n: Node<'a>| PlanFx::of(cat, n).fixed();
    let fixed = |l: &NodeList<'a>| l.iter().all(f);
    if plan.parallel_aware
        || plan.initPlan.len() != 0
        || !fixed(&plan.targetlist)
        || !fixed(&plan.qual)
    {
        return false;
    }
    let on_heap = |rel: u32| {
        let rte = (rel as usize)
            .checked_sub(1)
            .and_then(|r| pstmt.rtable.iter().nth(r))
            .and_then(|e| e.as_range_tbl_entry());
        rte.is_some_and(|e| heap(e.relid))
    };
    match node.node_tag() {
        T::T_SeqScan => node
            .as_seq_scan()
            .is_some_and(|s| on_heap(s.scan.scanrelid)),
        T::T_IndexScan => node.as_index_scan().is_some_and(|s| {
            on_heap(s.scan.scanrelid)
                && [
                    &s.indexqual,
                    &s.indexqualorig,
                    &s.indexorderby,
                    &s.indexorderbyorig,
                ]
                .into_iter()
                .all(fixed)
        }),
        T::T_IndexOnlyScan => node.as_index_only_scan().is_some_and(|s| {
            on_heap(s.scan.scanrelid)
                && [&s.indexqual, &s.recheckqual, &s.indexorderby]
                    .into_iter()
                    .all(fixed)
        }),
        T::T_Result => {
            node.as_result()
                .is_some_and(|r| r.resconstantqual.is_none_or(f))
                && chain_rereads(pstmt, cat, heap, plan.lefttree)
        }
        T::T_Limit => {
            node.as_limit().is_some_and(|l| {
                l.uniqOperators.is_empty()
                    && l.limitOffset.is_none_or(f)
                    && l.limitCount.is_none_or(f)
            }) && chain_rereads(pstmt, cat, heap, plan.lefttree)
        }
        T::T_SubqueryScan => chain_rereads(
            pstmt,
            cat,
            heap,
            node.as_subquery_scan().and_then(|s| s.subplan),
        ),
        _ => false,
    }
}
