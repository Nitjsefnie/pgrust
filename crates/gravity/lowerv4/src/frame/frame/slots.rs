//! Breaker slots named anew for a pipeline made a second time.
use super::*;

/// A deferred pipeline fills its slot out of program order, when another may hold the number that decompose freed: each
/// such slot takes the lowest number no pipeline uses. An Append's arms keep one number among them (D3219).
pub(crate) fn renumber_deferred(
    arena: gravity_program::ArenaRef,
    deferred: &[bool],
    pipelines: &mut [Pipeline],
    protos: &mut [gravity_program::protos::Proto],
    node: i32,
    mcx: mcx::Mcx<'_>,
) {
    let seeded = protos
        .iter()
        .any(|f| f.kind == gravity_program::protos::ProtoKind::Follows);
    for x in (0..pipelines.len()).filter(|&x| deferred.get(x) == Some(&true)) {
        let Some(s) = pipelines[x].produces() else {
            continue;
        };
        // arms and union feeds that fold into one production take one number, at the last of them
        let mut arms: Vec<usize> = feeds_at(protos, x)
            .into_iter()
            .flat_map(|f| {
                pipelines[f]
                    .produces()
                    .map_or_else(Vec::new, |s| arms_at(pipelines, protos, seeded, f, s, mcx))
            })
            .collect(); // alloc: Program
        arms.sort_unstable();
        if arms.last() != Some(&x) {
            continue;
        }
        let q = usize::try_from(pipelines[x].lazy_for).ok();
        let build = q.is_some_and(|q| {
            (0..q).rev().find(|&k| pipelines[k].produces() == Some(s)) == Some(x)
                && pipelines[q].consumes.contains(&s)
        });
        if build && q.is_some_and(|q| deferred.get(q) != Some(&true)) {
            continue;
        }
        let used = |t: u8| {
            pipelines
                .iter()
                .any(|p| p.produces() == Some(t) || p.consumes.contains(&t))
        };
        let Some(to) = (0..=u8::MAX)
            .find(|&t| !used(t))
            .filter(|&t| !build || t < 64)
        else {
            crate::refuse!(
                node,
                crate::admit::refusal::Reason::Width {
                    needed: 257,
                    have: if build { 64 } else { 256 }
                }
            )
        };
        for &a in &arms {
            if let Some(s) = pipelines[a].produces() {
                rename_slot(arena, pipelines, protos, a, s, to);
            }
        }
    }
    // a producer in program order that feeds a deferred reader lives until that reader's runner, past its freed number
    for x in (0..pipelines.len()).filter(|&x| deferred.get(x) != Some(&true)) {
        let Some(s) = pipelines[x].produces() else {
            continue;
        };
        let arms = arms_at(pipelines, protos, seeded, x, s, mcx);
        let Some(q) =
            deferred_runner(deferred, pipelines, x, s).filter(|_| arms.last() == Some(&x))
        else {
            continue;
        };
        if !(x + 1..=q.min(pipelines.len() - 1))
            .any(|z| deferred.get(z) != Some(&true) && pipelines[z].produces() == Some(s))
        {
            continue;
        }
        let used = |t: u8| {
            pipelines
                .iter()
                .any(|p| p.produces() == Some(t) || p.consumes.contains(&t))
        };
        let Some(to) = (0..=u8::MAX).find(|&t| !used(t)) else {
            crate::refuse!(
                node,
                crate::admit::refusal::Reason::Width {
                    needed: 257,
                    have: 256
                }
            )
        };
        arms.iter()
            .for_each(|&a| rename_slot(arena, pipelines, protos, a, s, to));
    }
}

fn deferred_runner(deferred: &[bool], pipelines: &[Pipeline], x: usize, s: u8) -> Option<usize> {
    let mut runner = None;
    for (m, d) in pipelines.iter().enumerate().skip(x + 1) {
        let reads = d
            .consumes
            .iter()
            .position(|&c| c == s)
            .is_some_and(|i| d.consumes_from.get(i).is_none_or(|l| l.0 as usize == x));
        if reads && deferred.get(m) == Some(&true) {
            runner = runner.max(
                usize::try_from(d.lazy_for)
                    .ok()
                    .map(|_| gravity_program::lazy_probe(pipelines, m)),
            );
        }
        if d.produces() == Some(s) {
            break;
        }
    }
    runner
}

/// Slot `s` of pipeline `x`'s life renamed `to`, with its readers, protocols and filters; a reader that also produces `s`
/// keeps the `Arms` of its own production, a later life (D3511).
pub(crate) fn rename_slot(
    arena: gravity_program::ArenaRef,
    pipelines: &mut [Pipeline],
    protos: &mut [gravity_program::protos::Proto],
    x: usize,
    s: u8,
    to: u8,
) {
    if let Some(b) = crate::frame::iface::breaker_of_mut(&mut pipelines[x]) {
        *b = b.in_slot(to);
    }
    let mut at = vec![x]; // alloc: Program
    for m in x + 1..pipelines.len() {
        let d = pipelines[m];
        if let Some(i) = d.consumes.iter().position(|&c| c == s) {
            let reads = d.consumes_from.get(i).map_or_else(
                || (x + 1..m).all(|k| pipelines[k].produces() != Some(s)),
                |l| l.0 as usize == x,
            );
            if reads {
                let mut n = Pipeline {
                    consumes: &[],
                    consumes_from: &[],
                    ..d
                };
                for (j, &c) in d.consumes.iter().enumerate() {
                    let c = if j == i { to } else { c };
                    n = match d.consumes_from.get(j) {
                        Some(&l) => n.consuming_from_in(arena, c, l),
                        None => n.consuming_in(arena, c),
                    };
                }
                if n.claims == (gravity_program::ClaimKind::SpillPartitions { slot: s }) {
                    n.claims = gravity_program::ClaimKind::SpillPartitions { slot: to };
                }
                if n.claims == (gravity_program::ClaimKind::BuildRecords { slot: s }) {
                    n.claims = gravity_program::ClaimKind::BuildRecords { slot: to };
                }
                pipelines[m] = n;
                at.push(m); // alloc: Program
            }
        }
        if d.produces() == Some(s) {
            break;
        }
    }
    let own = |p: &gravity_program::protos::Proto| {
        p.kind == gravity_program::protos::ProtoKind::Arms
            && p.pipeline as usize != x
            && pipelines[p.pipeline as usize].produces() == Some(s)
    };
    // a filter names its slot by `peer` alone
    use gravity_program::protos::ProtoKind::{Facts, Heads, RtFilter, TwoPass, Verdicts};
    let read = |p: &gravity_program::protos::Proto| {
        matches!(p.kind, RtFilter | TwoPass | Heads) && p.peer as usize == x
    };
    let named = |p: &gravity_program::protos::Proto| {
        p.slot == s
            && !matches!(p.kind, Facts | Verdicts)
            && (read(p) || at.contains(&(p.pipeline as usize)) && !own(p))
    };
    protos
        .iter_mut()
        .filter(|p| named(p))
        .for_each(|p| p.slot = to);
}
