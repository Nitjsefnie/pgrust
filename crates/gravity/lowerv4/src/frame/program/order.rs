//! Make-time pipeline references taken to program order.
use super::*;

/// Program order is `resolve`'s (each pass right after its `after`): every make-time pipeline reference, a graph index or a
/// pass's virtual id (`Px::add_pass`), becomes its program index: protocols' pipeline / peer, the two-pass admit's pass 1,
/// the lives slots are read from, join.buildside's skip mask (D276: `arg` bit 8 + p = pipeline p, p < 40).
pub(super) fn to_program(
    arena: ArenaRef,
    protos: &mut [gravity_program::protos::Proto],
    pipelines: &mut [Pipeline],
    at: &[u16],
    node: i32,
) {
    let map = |x: u16| {
        at.get(x as usize)
            .copied()
            .filter(|&i| i != u16::MAX)
            .unwrap_or(x)
    };
    crate::frame::tail::seeded_arms(protos, map); // B4c-2: a seeded drain's run ends at its drain
    for p in protos.iter_mut() {
        p.pipeline = map(p.pipeline);
        if peer_is_pipeline(p.kind) {
            p.peer = map(p.peer);
        }
        if p.kind == gravity_program::protos::ProtoKind::BuildSide {
            let field = ((1u64 << 40) - 1) << 8;
            let (mut m, mut out) = ((p.arg & field) >> 8, 0u64);
            while m != 0 {
                let q = map(m.trailing_zeros() as u16) as u32;
                m &= m - 1;
                if q >= 40 {
                    crate::refuse!(
                        node,
                        Reason::Width {
                            needed: q + 1,
                            have: 40
                        }
                    );
                }
                out |= 1 << q;
            }
            p.arg = (p.arg & !field) | (out << 8);
        }
    }
    // M7-SPILL B4b-1: an Arms run's slot is one life, the last arm's (the driver finishes it there): a reader naming an
    // earlier arm (a spill pair's probe `q`, whose graph reader names it) reads the run's last arm.
    // D3218: an arm ends in the last arm's breaker kind; a pipeline inside the span producing the same slot number under
    // another kind is no arm (B4d: a build between a seeded probe and its drain, under a number decompose reused, which
    // tail.rs `renumber_seeded` renames with its readers), so its readers keep its life
    let mut runs: Vec<(u16, u16, u8)> = protos
        .iter()
        .filter(|p| p.kind == gravity_program::protos::ProtoKind::Arms && p.arg >= 2)
        .map(|p| (p.pipeline, p.pipeline + p.arg as u16 - 1, p.slot))
        .collect(); // alloc: Program
    crate::frame::tail::union_runs(&mut runs); // B4c-2: same-first runs on one slot are one production
    let kinds: Vec<Option<gravity_abi::breaker::BreakerKind>> = pipelines
        .iter()
        .map(|p| p.breaker().map(|b| b.kind))
        .collect(); // alloc: Program
                    // nor is one a pipeline of the span reads: an arm is read past its run alone (a hash build between two probes of a run
                    // that fills a hash build too)
    let within: Vec<(u16, u8, u16)> = match runs.is_empty() {
        true => Vec::new(), // alloc: Program
        false => pipelines
            .iter()
            .enumerate()
            .flat_map(|(i, d)| {
                d.consumes
                    .iter()
                    .zip(d.consumes_from)
                    .map(move |(&s, l)| (i as u16, s, map(l.0)))
            })
            .collect(), // alloc: Program
    };
    let arm = |l: u16, z: u16, slot: u8| {
        kinds.get(l as usize) == kinds.get(z as usize)
            && !within
                .iter()
                .any(|&(i, s, x)| s == slot && x == l && i <= z)
    };
    let life = |slot: u8, l: u16| {
        runs.iter()
            .find(|&&(a, z, s)| s == slot && (a..z).contains(&l) && arm(l, z, slot))
            .map_or(l, |r| r.1)
    };
    for d in pipelines.iter_mut() {
        if let Some(a) = d.admit.as_mut() {
            a.pass1 = map(a.pass1);
        }
        if d.consumes
            .iter()
            .zip(d.consumes_from)
            .any(|(&s, l)| life(s, map(l.0)) != l.0)
        {
            let mut n = Pipeline {
                consumes: &[],
                consumes_from: &[],
                ..*d
            };
            for (&slot, l) in d.consumes.iter().zip(d.consumes_from) {
                n = n.consuming_from_in(arena, slot, LifeId(life(slot, map(l.0))));
            }
            *d = n;
        }
    }
}

/// D2841: whether kind `k`'s `peer` names a pipeline, which `to_program` maps to its program index. src.verdicts carries
/// the condition cache's varlena word mask there and runs.sort a fixed row's key count: values the map keeps. No `_` arm:
/// a new kind says which it is.
pub(super) const fn peer_is_pipeline(k: ProtoKind) -> bool {
    use ProtoKind as K;
    match k {
        K::Verdicts | K::SortMerge => false,
        K::TwoPass
        | K::OrderedSink
        | K::Width
        | K::Facts
        | K::RtFilter
        | K::BuildSide
        | K::Render
        | K::TopGroups
        | K::Observe
        | K::Arms
        | K::Prune
        | K::Walk
        | K::Fetch => true,
        K::OwnerTop
        | K::Route
        | K::Literals
        | K::Transition
        | K::SetFn
        | K::CodeCut
        | K::Heads
        | K::Drain
        | K::RightMarks
        | K::SemiMarks
        | K::HandOver
        | K::Spill
        | K::Spool
        | K::Feeds
        | K::SpoolChunks => true,
        K::Rerun
        | K::Cache
        | K::Init
        | K::ParallelOuter
        | K::Cte
        | K::SubHash
        | K::SubHashEpq
        | K::SubResult
        | K::Rescan
        | K::NestPrune
        | K::Generation
        | K::SetOp
        | K::PartTable
        | K::OwnedView => true,
        K::PartRuns
        | K::Window
        | K::Markable
        | K::KWay
        | K::CoSplit
        | K::Volatile
        | K::AggArena
        | K::Follows
        | K::TwoPassFloor
        | K::UserKeys
        | K::EmitRuns
        | K::GroupNames => true,
    }
}
