//! Which plain (not hashed) SubPlans a one-time gate asks before the rerun set of their node runs. A gate stands in the
//! prologue of its pipeline: in an inner a nest or a nested SubPlan embeds it runs at the re-open, ahead of the set, and
//! an InitPlan, a CTE or a hashed SubPlan's set may be run by such a gate, with whatever feeds it. A SubPlan such a gate
//! reads runs its own fills, over the parameters its plan reads from outside (`outside`), as PostgreSQL fills them when
//! the gate reaches it. Any other gate runs in a member of the set, after the fills mapped before it: there the set's run
//! is the one that fills. Where a pipeline ends is known only once the plan above it is mapped, so the statement is mapped
//! without those own fills first, and again with them where one is needed.
use gravity_program::{ArenaRef, ArenaVec};
use types_nodes::plannodes::PlannedStmt;

use crate::graph::PipelineGraph;
use crate::join::JoinDesc;
use crate::ops::shared::subplan::{refers, SubForm, SubPlanDesc};
use crate::walk::Builder;
use crate::{Op, PipelineNode, Refusal};

/// The parameters SubPlan `plan_id`'s plan reads from outside beyond `own` (its call's), those of one value for the whole
/// statement left out.
pub(crate) fn outside<'p>(stmt: &'p PlannedStmt<'p>, arena: ArenaRef, plan_id: i32, own: &dyn Fn(i32) -> bool) -> ArenaVec<i32> {
    let mut out: ArenaVec<i32> = ArenaVec::new_in(arena); // alloc: Cold
    if let Some(p) = crate::rerun::subplan_root(stmt, plan_id).and_then(|r| r.as_plan()).filter(|p| p.extParam.iter().any(|x| !own(x))) {
        let fixed = crate::rerun::fixed_params(stmt, arena);
        out.extend(p.extParam.iter().filter(|x| !own(*x) && !fixed.contains(x)));
    }
    out
}

/// `build`'s graph, mapped again with the own fills the first mapping shows are needed.
pub(crate) fn mapped<'p, 'f>(build: &dyn Fn() -> Builder<'p, 'f>, run: &dyn Fn(Builder<'p, 'f>) -> Result<PipelineGraph<'p>, Refusal>) -> Result<PipelineGraph<'p>, Refusal> {
    let b = build();
    let (stmt, arena) = (b.stmt, b.arena);
    let g = run(b)?;
    let ids = asked_ahead(&g, stmt, arena);
    if ids.is_empty() {
        return Ok(g);
    }
    let mut b = build();
    b.gate_fills = ids;
    run(b)
}

fn asked_ahead<'p>(g: &PipelineGraph<'p>, stmt: &'p PlannedStmt<'p>, arena: ArenaRef) -> ArenaVec<i32> {
    let mut out: ArenaVec<i32> = ArenaVec::new_in(arena); // alloc: Cold
    let mut asked = |p: &PipelineNode<'_>| {
        for d in p.ops.iter().filter_map(|o| if let Op::SubPlan(d) = o { Some(d) } else { None }).filter(|d| matches!(d.form, SubForm::Nested { .. })) {
            let gate = p.ops.iter().any(|o| matches!(o, Op::Gate(q) if refers(*q, d.plan_id)));
            if gate && !out.contains(&d.plan_id) && !outside(stmt, arena, d.plan_id, &|x| d.params.iter().any(|y| y == x)).is_empty() {
                out.push(d.plan_id); // alloc: Cold
            }
        }
    };
    // the pipelines an InitPlan, a CTE or a hashed set may run ahead: its own and all that feed it, by slot (an earlier
    // life of the slot's number counts too)
    let n = g.pipelines.len();
    let mut lazy: ArenaVec<bool> = ArenaVec::new_in(arena); // alloc: Cold
    lazy.extend((0..n).map(|q| g.init_plans.iter().any(|i| i.pipeline as usize == q) || matches!(g.pipelines[q].ops.last(), Some(Op::SubPlan(d)) if matches!(d.form, SubForm::Build))));
    for q in (0..n).rev() {
        if lazy[q] {
            for f in 0..q {
                lazy[f] |= g.pipelines[f].desc.produces().is_some_and(|s| g.pipelines[q].desc.consumes.contains(&s));
            }
        }
        if lazy[q] {
            asked(&g.pipelines[q]);
        }
        inners(&g.pipelines[q], &mut asked);
    }
    out
}

/// `f` over every pipeline embedded in `p`.
fn inners<'a, 'p>(p: &'a PipelineNode<'p>, f: &mut dyn FnMut(&'a PipelineNode<'p>)) {
    crate::walk::stack_check();
    for op in p.ops.iter() {
        if let Op::Join(JoinDesc::Nest { inner, .. }) | Op::SubPlan(SubPlanDesc { form: SubForm::Nested { inner }, .. }) = op {
            f(inner);
            inners(inner, f);
        }
    }
}
