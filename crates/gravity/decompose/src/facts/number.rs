//! Plan facts: the columns that hold a table's `numeric(p, s)` values.
use gravity_program::NumTypmod;
use types_nodes::list::NodeList;
use types_nodes::plannodes::PlannedStmt;
use types_nodes::Node;

use super::notnull::{all, node_of, Origin, DEPTH};
use crate::catalog::Facts;

/// Column `c` (from 0) of a plan node's `cols` as its table columns declare it, where it fits a word. A reader tests
/// each value: a cast may store another scale.
pub fn number<'p>(
    stmt: &'p PlannedStmt<'p>,
    f: &dyn Facts,
    cols: &NodeList<'_>,
    c: usize,
) -> Option<NumTypmod> {
    let n = node_of(stmt, cols)?;
    let typmod = core::cell::Cell::new(None);
    let same = |x: Origin<'_, 'p>| match x {
        Origin::Column(a) => {
            a.typid == types_core::catalog::NUMERICOID
                && typmod.replace(Some(a.typmod)).is_none_or(|t| t == a.typmod)
        }
        Origin::Computed(..) => false,
    };
    all(
        stmt,
        f,
        n,
        i16::try_from(c).ok()?.checked_add(1)?,
        DEPTH,
        &same,
    )
    .then_some(())?;
    Some(NumTypmod::of_typmod(typmod.get()?)).filter(|t| t.narrow())
}

/// The node of `cols` runs before any row leaves: in no later arm of an Append.
pub fn before_rows<'p>(stmt: &'p PlannedStmt<'p>, cols: &NodeList<'_>) -> bool {
    let Some(p) = node_of(stmt, cols).and_then(|n| n.as_plan()) else {
        return false;
    };
    stmt.planTree
        .is_some_and(|root| reaches(stmt, root, p.plan_node_id, DEPTH))
}

fn reaches<'p>(stmt: &'p PlannedStmt<'p>, n: Node<'p>, id: i32, depth: u8) -> bool {
    crate::walk::stack_check();
    let (Some(p), Some(depth)) = (n.as_plan(), depth.checked_sub(1)) else {
        return false;
    };
    let first = n.as_append().and_then(|a| a.appendplans.iter().next());
    let merged = n
        .as_merge_append()
        .into_iter()
        .flat_map(|m| m.mergeplans.iter());
    let cte = n
        .as_cte_scan()
        .and_then(|c| crate::rerun::subplan_root(stmt, c.ctePlanId));
    let sub = n.as_subquery_scan().and_then(|s| s.subplan);
    p.plan_node_id == id
        || [p.lefttree, p.righttree, first, cte, sub]
            .into_iter()
            .flatten()
            .chain(merged)
            .any(|c| reaches(stmt, c, id, depth))
}
