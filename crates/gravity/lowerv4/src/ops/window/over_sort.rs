//! A window over a full sort pulls its rows, so its store holds a partition or two and not every row beside the run.
use gravity_decompose::join::JoinDesc;
use gravity_decompose::ops::shared::sort::SortForm;
use gravity_decompose::ops::shared::subplan::SubForm;
use gravity_decompose::{Op, Source};
use gravity_program::protos::WINDOW_PRODUCERS_AHEAD;
use types_nodes::plannodes::WindowAgg;
use types_nodes::rawnodes::{
    FRAMEOPTION_END_CURRENT_ROW, FRAMEOPTION_END_UNBOUNDED_FOLLOWING, FRAMEOPTION_ROWS,
    FRAMEOPTION_START_UNBOUNDED_PRECEDING,
};

use crate::frame::px::Px;
use crate::graph::Gx;

/// `WINDOW_PRODUCERS_AHEAD` where WindowAgg `node` reads such a sort, else 0.
pub(super) fn producers(px: &Px<'_, '_>, node: i32) -> u64 {
    let ps = px.gx.pipelines();
    let window = |k: usize| {
        let (_, w) = super::lower::window_after_args(&ps[k].ops)?;
        let folds = folds(w.plan, w.functions.iter().all(|f| f.func.winagg));
        (w.plan.plan.plan_node_id == node).then_some((k, w.volatile_args || folds))
    };
    match (0..ps.len()).find_map(window) {
        Some((k, false)) if streams(px.gx, k) => WINDOW_PRODUCERS_AHEAD,
        _ => 0,
    }
}

/// The sort runs ahead, so not where the statement may never read it (an InitPlan, a build).
fn streams(gx: &Gx<'_, '_>, k: usize) -> bool {
    let ps = gx.pipelines();
    let feeder = |q: usize| match ps[q].source {
        Source::Breaker { slot } => gx.life_of(q, slot).map(|l| l.0 as usize),
        _ => None,
    };
    let Some((f, sort)) = feeder(k).and_then(|f| Some((f, feeder(f)?))) else {
        return false;
    };
    let full = |o: &Op<'_>| matches!(o, Op::Sort(s) if s.presorted == 0 && matches!(s.form, SortForm::Runs));
    if ps[f].desc.nconsumed() != 1 || !ps[sort].ops.last().is_some_and(full) {
        return false;
    }
    let read = |q: usize| {
        let mut slots = ps[q].desc.consumes.iter();
        slots.any(|&s| gx.life_of(q, s).is_some_and(|l| l.0 as usize == sort))
    };
    if (0..ps.len() + ps.inners().len()).any(|q| q != f && read(q)) {
        return false;
    }
    let build = |o: &Op<'_>| match o {
        Op::SubPlan(d) => matches!(d.form, SubForm::Build),
        Op::Join(d) => matches!(d, JoinDesc::Build { .. }),
        _ => false,
    };
    let builds = (0..ps.len()).filter(|&q| ps[q].ops.iter().any(build));
    let inits = gx.graph.init_plans.iter().map(|i| i.pipeline as usize);
    gx.graph.exact.is_empty() && !gx.with_producers(inits.chain(builds)).contains(&k)
}

/// Whether every function is an aggregate over its whole partition: an eager fill folds those as it stores the rows.
fn folds(w: &WindowAgg<'_>, aggregates: bool) -> bool {
    let has = |o: i32| w.frameOptions & o != 0;
    let peers = w.ordNumCols == 0 && !has(FRAMEOPTION_ROWS) && has(FRAMEOPTION_END_CURRENT_ROW);
    aggregates
        && has(FRAMEOPTION_START_UNBOUNDED_PRECEDING)
        && (has(FRAMEOPTION_END_UNBOUNDED_FOLLOWING) || peers)
}
