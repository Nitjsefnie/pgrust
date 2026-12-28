use super::*;

/// The innermost set holding CTE `k`.
pub(crate) fn rearm_set(gx: &Gx<'_, '_>, k: usize) -> Option<usize> {
    let rs = &gx.graph.reruns;
    let holds = |i: &usize| rs[*i].pipelines.contains(&(k as u16));
    let all = || (0..rs.len()).filter(holds);
    let mut sets = all();
    let (first, second) = (sets.next()?, sets.next());
    if second.is_none() {
        return Some(first);
    }
    let inside = |a: usize, b: usize| rs[a].pipelines.iter().all(|m| rs[b].pipelines.contains(m));
    if !all().all(|i| rs[i].plan_id == RECURSIVE_SET) {
        return None;
    }
    all().find(|&i| all().all(|j| j == i || inside(i, j)))
}

/// Whether a rerun set clears CTE `k`'s store, filled again at the next read (ExecReScanCteScan): the set, alone, holds its
/// whole plan and every reader. A recursive union's working table is filled by the union, never by the CTE's pull.
pub(crate) fn rearms(gx: &Gx<'_, '_>, k: usize) -> bool {
    let Some(i) = gx
        .graph
        .init_plans
        .iter()
        .find(|i| i.pipeline as usize == k && matches!(i.link, SubLink::Cte))
    else {
        return false;
    };
    let Some(r) = rearm_set(gx, k).map(|s| &gx.graph.reruns[s]) else {
        return false;
    };
    if eager(gx, k, i).is_some() || drains(gx, k) || feeds(gx, k, |op| matches!(op, Op::Lock(_))) {
        return false;
    }
    let body = fed(gx, k);
    let term = |q: usize| {
        gx.graph.reruns.iter().any(|t| {
            t.plan_id == RECURSIVE_SET
                && t.pipelines.contains(&(q as u16))
                && t.pipelines.iter().all(|&m| body.contains(&(m as usize)))
        })
    };
    let ps = gx.pipelines();
    let via_owner = |p: usize| {
        let mut ins = (ps.len()..ps.end())
            .filter(|&i| root_of(gx, i) == p && reads(gx, i).contains(&k))
            .peekable();
        ins.peek().is_some()
            && ins.all(|i| crate::rerun::sets::owner_set(gx, i) == Some((r.node_id, r.plan_id)))
    };
    let work = |q: usize| {
        r.plan_id == RECURSIVE_SET && (0..ps.len()).any(|p| ps[p].ops.iter().any(|o| matches!(o, Op::SetOp(SetDesc::Iter(d)) if r.pipelines.contains(&d.body) && gx.life_of(p, d.work).is_some_and(|l| l.0 as usize == q))))
    };
    // another CTE that no set re-runs only appends to its store
    let once = |q: usize| {
        !gx.graph
            .reruns
            .iter()
            .any(|t| t.pipelines.contains(&(q as u16)))
    };
    let apart: PgVec<'_, usize> = body
        .iter()
        .copied()
        .filter(|&c| c != k && is_cte(gx, c) && once(c))
        .flat_map(|c| fed(gx, c))
        .collect_in(gx.mcx);
    let kept = |q: usize| r.plan_id == RECURSIVE_SET && q != k && once(q);
    body.iter().all(|&q| {
        r.pipelines.contains(&(q as u16)) || term(q) || work(q) || apart.contains(&q) || kept(q)
    }) && (0..ps.len())
        .filter(|&p| p != k && reads(gx, p).contains(&k))
        .all(|p| r.pipelines.contains(&(p as u16)) || via_owner(p))
}

fn root_of(gx: &Gx<'_, '_>, mut q: usize) -> usize {
    let ps = gx.pipelines();
    while q >= ps.len() {
        q = ps.inners()[q - ps.len()].0 .0;
    }
    q
}

/// Whether embedded inner `ik` reads a CTE that its owner's set re-arms before each re-open.
pub(crate) fn rearmed_inner(gx: &Gx<'_, '_>, ik: usize) -> bool {
    let Source::Breaker { slot } = gx.pipelines()[ik].source else {
        return false;
    };
    let Some(k) = gx.life_of(ik, slot).map(|l| l.0 as usize) else {
        return false;
    };
    let set = crate::rerun::sets::owner_set(gx, ik);
    let holds = |r: &gravity_decompose::graph::Rerun| {
        Some((r.node_id, r.plan_id)) == set
            || set.is_none() && r.pipelines.contains(&(root_of(gx, ik) as u16))
    };
    rearms(gx, k)
        && gx
            .graph
            .reruns
            .iter()
            .any(|r| r.pipelines.contains(&(k as u16)) && holds(r))
}
