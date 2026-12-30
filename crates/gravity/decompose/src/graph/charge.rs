use types_nodes::list::IntList;
use types_nodes::plannodes::Plan;
use types_nodes::primnodes::{SubLinkType, SubPlan};

/// An InitPlan as `eager_mask` weighs it: the PARAM_EXEC ids it sets and its planner charge (none: a CTE's, never early).
#[derive(Clone, Copy, Debug)]
pub struct InitCharge<'p> {
    pub plan_id: i32,
    pub sets: &'p IntList<'p>,
    pub cost: Option<f64>,
}

impl<'p> InitCharge<'p> {
    /// What SS_charge_for_initplans adds for `s` to the node it hangs on.
    pub fn of(s: &'p SubPlan<'p>) -> Self {
        let cost =
            (s.subLinkType != SubLinkType::CTE_SUBLINK).then_some(s.startup_cost + s.per_call_cost);
        InitCharge {
            plan_id: s.plan_id,
            sets: &s.setParam,
            cost,
        }
    }
}

/// Scan `plan`'s own total cost, less the InitPlans SS_charge_for_initplans added to it.
pub fn scan_charge(plan: &Plan<'_>) -> f64 {
    plan.total_cost
        - plan
            .initPlan
            .iter()
            .filter_map(|n| n.as_sub_plan())
            .map(|s| s.startup_cost + s.per_call_cost)
            .sum::<f64>()
}

/// Which of `ids` a scan may run at its open (bit `i`: `ids[i]`): each InitPlan counted once, their charges together stay
/// under the scan's own cost; a cost that is not held is no.
pub fn eager_mask(scan: Option<f64>, inits: &[InitCharge<'_>], ids: &[i32]) -> u64 {
    let Some(scan) = scan else { return 0 };
    let sets = |i: &InitCharge<'_>, id: i32| i.sets.iter().any(|p| p == id);
    let (mut mask, mut spent) = (0u64, 0.0f64);
    for (b, &id) in ids.iter().enumerate().take(64) {
        let mut add = 0.0f64;
        for (n, i) in inits.iter().enumerate().filter(|(_, i)| sets(i, id)) {
            let once = inits[..n]
                .iter()
                .any(|e| e.plan_id == i.plan_id && sets(e, id));
            let early = ids[..b].iter().enumerate().any(|(e, &x)| {
                mask & (1 << e) != 0 && inits.iter().any(|q| q.plan_id == i.plan_id && sets(q, x))
            });
            if !once && !early {
                add += i.cost.unwrap_or(f64::INFINITY);
            }
        }
        if spent + add < scan {
            spent += add;
            mask |= 1 << b;
        }
    }
    mask
}
