use super::*;

/// Whether a rerun set of the CTE's plan reads rows made once outside it: a store of its own is refused then (D2081).
pub(super) fn reruns_over_a_run(b: &Builder<'_, '_>, sets: usize) -> bool {
    let g = &b.graph;
    let whole = |s: u8, d: &crate::graph::BreakerDecl<'_>| {
        let sort = d.breaker.kind == BreakerKind::Sort && d.breaker.spill == Spill::None;
        sort || matches!(
            d.breaker.kind,
            BreakerKind::HashBuild | BreakerKind::PlainAgg
        ) || b.ctes.iter().any(|c| c.1 == s)
    };
    g.reruns[sets..]
        .iter()
        .filter(|r| r.plan_id != crate::ops::shared::setop::RECURSIVE_SET)
        .any(|r| {
            r.pipelines
                .iter()
                .filter_map(|&q| g.pipelines.get(q as usize))
                .any(|p| {
                    let own = if let Source::Breaker { slot } = p.source {
                        Some(slot)
                    } else {
                        None
                    };
                    p.desc.consumes.iter().copied().chain(own).any(|s| {
                        crate::breakers::decl_of(g, s)
                            .is_some_and(|d| !r.pipelines.contains(&d.producer) && !whole(s, d))
                    })
                })
        })
}

/// Whether CTE `plan_id` needs a store of its own, not `spool`'s shortcut onto its breaker's slot: it is read on demand (in an
/// InitPlan, a hashed SubPlan, another CTE's plan) and outside that too, by two readers of one sorted run (a spilled run
/// serves one), or by nobody, where PostgreSQL never starts it.
pub(super) fn read_on_demand(b: &Builder<'_, '_>, plan_id: i32, sorted: bool) -> bool {
    let stmt = b.stmt;
    let scan = |x: Node<'_>| {
        usize::from(
            x.node_tag() == NodeTag::T_CteScan
                && x.as_cte_scan().is_some_and(|c| c.ctePlanId == plan_id),
        )
    };
    let (mut inside, mut all, mut ctes, mut in_ctes) = (0, 0, 0, 0);
    crate::rerun::each_plan_node(stmt, &mut |n| {
        all += scan(n);
        let Some(p) = n.as_plan() else { return };
        for s in p
            .initPlan
            .iter()
            .filter_map(|x| x.as_sub_plan())
            .filter(|s| link_of(s.subLinkType) != SubLink::Cte)
        {
            if let Some(r) = crate::rerun::subplan_root(stmt, s.plan_id) {
                crate::rerun::each_node(r, &mut |x| inside += scan(x));
            }
        }
        for s in p
            .initPlan
            .iter()
            .filter_map(|x| x.as_sub_plan())
            .filter(|s| link_of(s.subLinkType) == SubLink::Cte && s.plan_id != plan_id)
        {
            if let Some(r) = crate::rerun::subplan_root(stmt, s.plan_id) {
                let mut here = 0;
                crate::rerun::each_node(r, &mut |x| here += scan(x));
                ctes += usize::from(here > 0);
                in_ctes += here;
            }
        }
        // lowerv4 may build a hashed SubPlan's set at its first probe
        let mut hashed = |s: &SubPlan<'_>| {
            if let Some(r) = crate::rerun::subplan_root(stmt, s.plan_id).filter(|_| s.useHashTable)
            {
                crate::rerun::each_node(r, &mut |x| inside += scan(x));
            }
        };
        for e in p.qual.iter().chain(p.targetlist.iter()) {
            each_sub(e, &mut hashed);
        }
    });
    all == 0
        || !started(b, plan_id)
        || (inside > 0 && all > 1)
        || ctes > 1
        || (ctes == 1 && all > in_ctes)
        || (sorted && all > 1)
}

fn started(b: &Builder<'_, '_>, plan_id: i32) -> bool {
    let subplans = &b.stmt.subplans;
    let writes = |n: Node<'_>| n.node_tag() == NodeTag::T_ModifyTable;
    // 0 not asked, 1 asked, 2 its own calls marked too
    let mut state: ArenaVec<u8> = ArenaVec::new_in(b.arena); // alloc: Cold
    state.extend(subplans.iter().map(|r| u8::from(r.is_some_and(writes))));
    let mark = |root: Node<'_>, state: &mut [u8]| {
        crate::rerun::each_node(root, &mut |n| {
            let mut ask = |id: i32| {
                if let Some(s) = usize::try_from(id - 1).ok().and_then(|i| state.get_mut(i)) {
                    *s = (*s).max(1);
                }
            };
            if let Some(c) = n.as_cte_scan() {
                ask(c.ctePlanId);
            }
            let inits = n
                .as_plan()
                .into_iter()
                .flat_map(|p| p.initPlan.iter())
                .filter_map(|s| s.as_sub_plan());
            inits
                .filter(|s| link_of(s.subLinkType) != SubLink::Cte)
                .for_each(|s| ask(s.plan_id));
            own_lists(n, &mut |e| each_sub(e, &mut |s| ask(s.plan_id)));
        })
    };
    if let Some(root) = b.stmt.planTree {
        mark(root, &mut state);
    }
    while let Some(i) = state.iter().position(|&s| s == 1) {
        state[i] = 2;
        if let Some(root) = crate::rerun::subplan_root(b.stmt, i as i32 + 1) {
            mark(root, &mut state);
        }
    }
    usize::try_from(plan_id - 1)
        .ok()
        .and_then(|i| state.get(i))
        .is_some_and(|&s| s > 0)
}

pub(super) fn read_never(b: &Builder<'_, '_>, plan_id: i32) -> bool {
    use crate::rerun::each_node;
    let mut hit = false;
    let mut scan = |root: Node<'_>| {
        each_node(root, &mut |x| {
            hit |= x.as_cte_scan().is_some_and(|c| c.ctePlanId == plan_id)
        })
    };
    crate::rerun::each_plan_node(b.stmt, &mut |n| {
        if let Some(inner) = n.as_nest_loop().and_then(|_| n.as_plan()?.righttree) {
            scan(inner);
        }
        own_lists(n, &mut |e| {
            each_sub(e, &mut |s| {
                if let Some(r) = crate::rerun::subplan_root(b.stmt, s.plan_id) {
                    scan(r);
                }
            })
        });
    });
    hit
}

/// Whether the statement has a one-time filter and a WITH query written after CTE `plan_id`, which the filter may ask. A CTE
/// without a store of its own runs before that one is filled, so its error or VOLATILE call would show where the filter
/// lets no row through.
pub(super) fn gated(b: &Builder<'_, '_>, plan_id: i32) -> bool {
    let (mut filter, mut later) = (false, false);
    crate::rerun::each_plan_node(b.stmt, &mut |n| {
        filter |= n.as_result().is_some_and(|r| r.resconstantqual.is_some());
        let inits = n
            .as_plan()
            .into_iter()
            .flat_map(|p| p.initPlan.iter())
            .filter_map(|i| i.as_sub_plan());
        later |= inits
            .into_iter()
            .any(|s| s.plan_id > plan_id && matches!(link_of(s.subLinkType), SubLink::Cte));
    });
    filter && later
}
