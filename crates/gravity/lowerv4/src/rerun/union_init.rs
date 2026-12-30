use crate::graph::Gx;

/// Emit `e` of feed `k` is an InitPlan's whose every arm decompose capped (`PipelineGraph::capped_inits`), run once: a
/// rerun set or a recheck runs one again and does not clear the union's count words, so there each arm counts its own rows.
pub(super) fn capped_init(gx: &Gx<'_, '_>, k: usize, e: usize) -> bool {
    let g = &gx.graph;
    let once = !g
        .reruns
        .iter()
        .any(|r| r.pipelines.contains(&(k as u16)) || r.pipelines.contains(&(e as u16)));
    once && g.init_plans.iter().any(|i| {
        i.slot.is_none()
            && i.pipeline as usize == e
            && g.capped_inits.contains(&i.plan_id)
            && !g.epq_fresh.contains(&i.plan_id)
            && !g.recheck_inits.contains(&i.plan_id)
    })
}
