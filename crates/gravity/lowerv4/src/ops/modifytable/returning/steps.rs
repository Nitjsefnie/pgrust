//! The steps a write with RETURNING takes, by what it also checks.
use super::*;

/// Every SubPlan of the write is its RETURNING list's: a step after it.
pub(crate) fn returning_only(w: &WriteDesc<'_>) -> bool {
    use gravity_decompose::expr::has_subplan;
    let list = |l: &types_nodes::NodeList<'_>| l.iter().any(has_subplan);
    let oc = w
        .on_conflict
        .as_ref()
        .is_some_and(|oc| list(oc.set) || oc.filter.is_some_and(has_subplan));
    let ret = |l: &types_nodes::NodeList<'_>| l.iter().any(ret_sub);
    matches!(w.cmd, Cmd::Insert | Cmd::Update | Cmd::Delete)
        && w.merge.is_none()
        && w.targets.len() == 1
        && w.returning.is_some_and(ret)
        && !oc
        && !w.checks.iter().any(|c| has_subplan(c.qual))
}

/// Checks' SubPlans run before the row is written, the list's after it, as in PostgreSQL.
pub(crate) fn returning_and_checks(w: &WriteDesc<'_>) -> bool {
    use gravity_decompose::expr::has_subplan;
    let sub = |n: types_nodes::Node<'_>| {
        n.as_list()
            .map_or_else(|| has_subplan(n), |l| l.iter().any(has_subplan))
    };
    matches!(w.cmd, Cmd::Insert | Cmd::Update)
        && w.merge.is_none()
        && w.on_conflict.is_none()
        && w.targets.len() == 1
        && w.returning.is_some_and(|l| l.iter().any(ret_sub))
        && w.checks.iter().any(|c| sub(c.qual))
}

pub(super) fn ret_steps_only(p: &PipelineNode<'_>, j: usize, w: &WriteDesc<'_>) -> bool {
    returning_and_checks(w)
        && p.ops[j + 1..proj_at(p, j)]
            .iter()
            .all(|o| matches!(o, Op::SubPlan(d) if ret_only_sub(w, d.plan_id)))
}

fn ret_sub(n: types_nodes::Node<'_>) -> bool {
    use types_nodes::NodeTag;
    let mut found = false;
    crate::ops::modifytable::ret_cols::walk(n, &mut |x| {
        found |= matches!(
            x.node_tag(),
            NodeTag::T_SubPlan | NodeTag::T_AlternativeSubPlan
        );
        !found
    });
    found
}

pub(crate) fn ret_only_sub(w: &WriteDesc<'_>, id: i32) -> bool {
    w.reads_own(id) && !gravity_decompose::ops::shared::modifytable::refers(w, id)
}

/// Steps between a MERGE and its list run per returned row.
pub(crate) fn merge_ret_steps(p: &PipelineNode<'_>, j: usize, w: &WriteDesc<'_>) -> bool {
    w.merge.is_some()
        && w.targets.len() == 1
        && p.ops[j + 1..proj_at(p, j)]
            .iter()
            .all(|o| matches!(o, Op::SubPlan(d) if ret_only_sub(w, d.plan_id)))
}
