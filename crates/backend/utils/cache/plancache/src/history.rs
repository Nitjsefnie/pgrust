use super::*;

pub fn CachedPlanCounts(h: CachedPlanSourceHandle) -> (i64, i64) {
    with_source(h, |src| (src.num_generic_plans, src.num_custom_plans))
}

/// What a source has learnt about custom and generic plans.
#[derive(Clone, Copy)]
pub struct PlanHistory {
    generic_cost: f64,
    total_custom_cost: f64,
    num_generic_plans: i64,
    num_custom_plans: i64,
}

pub fn CachedPlanHistory(h: CachedPlanSourceHandle) -> PlanHistory {
    with_source(h, |src| PlanHistory {
        generic_cost: src.generic_cost,
        total_custom_cost: src.total_custom_cost,
        num_generic_plans: src.num_generic_plans,
        num_custom_plans: src.num_custom_plans,
    })
}

/// For a source made in place of an invalidated one, which C keeps with its counts.
pub fn SetCachedPlanHistory(h: CachedPlanSourceHandle, past: PlanHistory) {
    with_cache(|pc| {
        let src = source_mut(pc, h);
        src.generic_cost = past.generic_cost;
        src.total_custom_cost = past.total_custom_cost;
        src.num_generic_plans = past.num_generic_plans;
        src.num_custom_plans = past.num_custom_plans;
    });
}
