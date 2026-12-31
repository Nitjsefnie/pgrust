//! WHERE CURRENT OF over a cursor whose statement the planner rewrote (a correlated subquery made a join): PostgreSQL's
//! plan of it is a scan with a subplan, and the row it names is that scan's. `PlannedStmt.asWritten.scan` names the
//! table; every row of the plan holds one row of it, so the scan's identity passes up through the joins.
use mcx::Mcx;
use types_core::catalog::{OIDOID, TIDOID};
use types_error::PgResult;
use types_nodes::plannodes::PlannedStmt;
use types_nodes::primnodes::{INNER_VAR, OUTER_VAR};
use types_nodes::{Node, NodeTag as T};

use super::{append, scanrelid, var};

/// The node WHERE CURRENT OF is judged by: the scan the statement as written reads, or else the plan's root.
pub(super) fn root<'a>(pstmt: &PlannedStmt<'a>) -> Option<Node<'a>> {
    let rel = pstmt.asWritten.scan;
    let found = pstmt
        .planTree
        .filter(|_| rel != 0)
        .and_then(|n| find(n, rel));
    found.or(pstmt.planTree)
}

/// The two inputs whose rows pass through `n` whole, the outer one first.
fn inputs<'a>(n: Node<'a>) -> [Option<Node<'a>>; 2] {
    let Some(p) = n.as_plan() else {
        return [None, None];
    };
    match n.node_tag() {
        T::T_Result | T::T_Limit | T::T_Sort | T::T_IncrementalSort | T::T_Material | T::T_Hash => {
            [p.lefttree, None]
        }
        T::T_NestLoop | T::T_MergeJoin | T::T_HashJoin => [p.lefttree, p.righttree],
        _ => [None, None],
    }
}

/// The plan copy of a statement the planner rewrote, the two columns resjunk at its root; `None` for any other.
pub fn junk_plan(
    mcx: Mcx<'static>,
    pstmt: &PlannedStmt<'static>,
) -> PgResult<Option<&'static PlannedStmt<'static>>> {
    let rel = pstmt.asWritten.scan;
    let scan = root(pstmt).filter(|n| rel != 0 && scanrelid(*n) == Some(rel));
    if scan.is_none() || pstmt.planTree.and_then(scanrelid) == Some(rel) {
        return Ok(None);
    }
    let copy = copyfuncs::copy_utility_planned_stmt(mcx, pstmt)?;
    let Some(top) = copy.planTree else {
        return Ok(None);
    };
    Ok(add(mcx, top, rel, true)?.map(|_| copy))
}

fn find(n: Node<'_>, rel: u32) -> Option<Node<'_>> {
    stack_depth_core::check_stack_depth_or_panic();
    if scanrelid(n) == Some(rel) {
        return Some(n);
    }
    inputs(n).into_iter().flatten().find_map(|c| find(c, rel))
}

/// Thread the identity of the scan of `rel` up to `n`: the resno of its `ctid` column (`tableoid` the next).
/// `junk`: the two at `n` are resjunk.
pub(super) fn add(
    mcx: Mcx<'static>,
    n: Node<'static>,
    rel: u32,
    junk: bool,
) -> PgResult<Option<i16>> {
    stack_depth_core::check_stack_depth()?;
    if scanrelid(n) == Some(rel) {
        let (ctid, toid) = (
            var(mcx, rel as i32, -1, TIDOID)?,
            var(mcx, rel as i32, -6, OIDOID)?,
        );
        return append(mcx, n, ctid, toid, junk);
    }
    for (c, varno) in inputs(n).into_iter().zip([OUTER_VAR, INNER_VAR]) {
        let Some(c) = c.filter(|c| find(*c, rel).is_some()) else {
            continue;
        };
        let Some(at) = add(mcx, c, rel, false)? else {
            return Ok(None);
        };
        let (ctid, toid) = (
            var(mcx, varno, at, TIDOID)?,
            var(mcx, varno, at + 1, OIDOID)?,
        );
        return append(mcx, n, ctid, toid, junk);
    }
    Ok(None)
}
