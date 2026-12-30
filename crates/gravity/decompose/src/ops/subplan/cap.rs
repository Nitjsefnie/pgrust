use types_nodes::plannodes::PlannedStmt;
use types_nodes::{Node, NodeTag};

use crate::graph::{Bound, Op};
use crate::ops::shared::subplan::SubLink;
use crate::walk::{Builder, Open};

/// Caps the arms of the union InitPlan `plan_id` reads, where its plan runs once: a plan of an outer row's parameter
/// runs again for each, and there an arm with a cap has no form.
pub(super) fn cap_union<'p>(
    b: &mut Builder<'p, '_>,
    open: &Open<'p>,
    link: SubLink,
    root: Node<'p>,
    plan_id: i32,
) {
    let set = |b: &Builder<'p, '_>, x: i32| {
        b.graph
            .init_plans
            .iter()
            .any(|i| i.params.iter().any(|q| q == x))
    };
    let once = root
        .as_plan()
        .is_some_and(|p| p.extParam.iter().all(|x| set(b, x)));
    let capped =
        once && first_rows(open, link).is_some_and(|n| crate::ops::window::cap_arms(b, open, n));
    if capped && !rechecks_unsited(b.stmt) {
        b.graph.capped_inits.push(plan_id);
    }
}

/// The statement writes or locks where `recheck_site` finds no one place (a write inside a WITH): a recheck may run any
/// InitPlan again, and neither `recheck_inits` nor `epq_fresh` names it.
fn rechecks_unsited<'p>(stmt: &'p PlannedStmt<'p>) -> bool {
    let mut any = false;
    crate::rerun::each_plan_node(stmt, &mut |x| {
        any |= matches!(x.node_tag(), NodeTag::T_LockRows | NodeTag::T_ModifyTable)
    });
    any && super::recheck_site(stmt).is_none()
}

/// The rows an InitPlan over a union reads of it before PostgreSQL stops: the first one under an EXISTS, those up to a
/// constant LIMIT's last; none where it reads them all, or a filter above the arms drops some. Each arm takes them as its
/// cap (window.rs `cap_arms`), so the arms behind the last row read nothing.
fn first_rows(open: &Open<'_>, link: SubLink) -> Option<i64> {
    let drops = |op: &Op<'_>| !matches!(op, Op::Project(_));
    let at = open.ops.iter().position(drops);
    let (count, skipped) = match at.map(|i| &open.ops[i]) {
        None => (i64::MAX, 0),
        Some(Op::Limit {
            count,
            offset,
            ties: None,
        }) => {
            let read = |b: &Bound<'_>, all: i64| match *b {
                Bound::All => Some(all),
                Bound::Const(n) => (n >= 0).then_some(n),
                Bound::Expr(_) => None,
            };
            (read(count, i64::MAX)?, read(offset, 0)?)
        }
        Some(_) => return None,
    };
    // what follows a LIMIT may drop its rows
    let first = link == SubLink::Exists && open.ops.iter().filter(|op| drops(op)).count() < 2;
    let count = if first { count.min(1) } else { count };
    Some(count.saturating_add(skipped)).filter(|&n| count >= 1 && n < i64::MAX)
}
