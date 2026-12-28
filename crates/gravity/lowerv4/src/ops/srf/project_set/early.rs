use super::*;

/// The entries that act and stand before a set function whose arguments act: PostgreSQL evaluates the list left to right.
pub(crate) fn early_entries<'g>(px: &Px<'g, '_>, k: usize, j: usize) -> PgVec<'g, i16> {
    let mcx = px.mcx();
    let gx = px.gx;
    let p = &gx.pipelines()[k];
    let Some(Op::Srf(d)) = p.ops.get(j) else {
        return PgVec::new_in(mcx);
    };
    let ecx = effects::Cx::without_stmt(gx.facts, px.arena);
    let acting = |e| effects::of_expr(&ecx, e, &effects::PLAIN).acts || acting_subplan(p, e);
    let (mut out, mut pending): (PgVec<'g, i16>, PgVec<'_, i16>) =
        (PgVec::new_in(mcx), PgVec::new_in(mcx));
    for te in d.tlist.iter().filter_map(|n| n.as_target_entry()) {
        match d.functions.iter().find(|f| f.resno == te.resno) {
            Some(f) if f.args.iter().any(&acting) => out.extend_in(pending.drain(..)),
            Some(_) => {}
            None if !plain(te.expr) && acting(te.expr) => pending.push_in(te.resno),
            None => {}
        }
    }
    out
}

pub(super) fn acting_subplan(p: &gravity_decompose::PipelineNode<'_>, e: Node<'_>) -> bool {
    let mut hit = false;
    gravity_decompose::expr::walk(e, &mut |x| {
        hit |= x.as_sub_plan().is_some_and(|s| {
            p.ops
                .iter()
                .any(|o| matches!(o, Op::SubPlan(t) if t.plan_id == s.plan_id && t.effects().acts))
        });
        !hit
    });
    hit
}

/// Evaluating it cannot raise.
pub(super) fn plain(e: Node<'_>) -> bool {
    crate::stack_check();
    match e.node_tag() {
        NodeTag::T_Var | NodeTag::T_Const => true,
        NodeTag::T_RelabelType => e.as_relabel_type().is_some_and(|r| plain(r.arg)),
        _ => false,
    }
}
