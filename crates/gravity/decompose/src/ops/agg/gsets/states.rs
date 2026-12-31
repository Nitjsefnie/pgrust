use types_nodes::primnodes::AGGKIND_NORMAL;

use super::*;

// shortcut: fixed, as a kept admission outlives the hash_mem it was planned under
const STATES_MAX: u64 = 64 << 20;

/// Hashed sets keep every state to the input's end: past the bound the node runs by rows.
pub(super) fn bounded<'p>(
    b: &Builder<'p, '_>,
    a: &'p Agg<'p>,
    k: Kind,
    id: i32,
) -> Result<(), Refusal> {
    let nodes = || core::iter::once(a).chain(a.chain.iter().filter_map(|n| n.as_agg()));
    if !nodes().any(|n| n.aggstrategy == AGG_SORTED) {
        return Ok(());
    }
    let mut calls = 0u64;
    for e in a.plan.targetlist.iter().chain(a.plan.qual.iter()) {
        expr::run_aggrefs(e, &mut |r| {
            calls += r.as_aggref().is_some_and(|r| holds_rows(b, a, r)) as u64
        });
    }
    // 4 KiB: a small array_agg
    let groups = nodes().fold(0u64, |t, n| t.saturating_add(n.numGroups.max(0) as u64));
    if calls > 0 && groups.saturating_mul(a.transitionSpace.max(calls << 12)) > STATES_MAX {
        return Err(Refusal::shape(
            k,
            id,
            "sorted grouping sets whose aggregate states, all held at once, pass memory",
        ));
    }
    Ok(())
}

fn holds_rows<'p>(
    b: &Builder<'p, '_>,
    a: &'p Agg<'p>,
    r: &types_nodes::primnodes::Aggref<'_>,
) -> bool {
    let ordered = r.aggkind != AGGKIND_NORMAL || !r.aggorder.is_nil();
    let byref = |t| typefacts::facts_of(b.facts, t).is_none_or(|f| !f.byval);
    ordered && !crate::facts::order::value_listed(b, r)
        || crate::facts::stream::hosted_state(b, a, r)
        || aggtab::row(r.aggfnoid).is_none() && byref(r.aggtranstype)
}
