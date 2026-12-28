//! The check that a lowered program assembles, and the runs filled ahead.
use super::*;

/// Whether what CTE `p` shares with a pipeline outside its pulled set is made before any pull, by union feeds in program
/// order; what the set reads is held through the CTE's last reader then.
pub(super) fn fed_ahead(
    pipelines: &mut [Pipeline],
    protos: &[gravity_program::protos::Proto],
    deferred: &[bool],
    p: usize,
    set: &gravity_program::protos::Members,
) -> bool {
    use gravity_program::protos::{arms_of, members_in, producers_in, ProtoKind};
    let last_feed: Vec<_> = protos
        .iter()
        .filter(|x| x.kind != ProtoKind::Feeds)
        .copied()
        .collect(); // alloc: Program
    if !members_in(pipelines, &last_feed, p).shared.is_empty() {
        return false;
    }
    let Some(out) = pipelines[p].produces() else {
        return false;
    };
    let last = last_pull(pipelines, deferred, p, out).unwrap_or(p);
    let mut read: Vec<usize> = Vec::new(); // alloc: Program
    for r in set.shared.iter().rev().map(|&r| r as usize) {
        if set
            .members
            .iter()
            .any(|&m| producers_in(pipelines, protos, m as usize).any(|x| x == r))
            || protos.iter().any(|x| {
                x.kind == ProtoKind::Feeds
                    && x.peer as usize == r
                    && read.contains(&(x.pipeline as usize))
            })
        {
            read.push(r); // alloc: Program
        }
    }
    let held = |r: usize| {
        let arms = |s: u8| arms_of(pipelines, protos, r, s);
        pipelines[r].produces().is_none_or(|s| {
            !(r + 1..=last).any(|j| pipelines[j].produces() == Some(s) && !arms(s).contains(&j))
        })
    };
    if set
        .shared
        .iter()
        .any(|&r| deferred[r as usize] || pipelines[r as usize].lazy_for >= 0)
        || !read.iter().all(|&r| held(r))
    {
        return false;
    }
    for r in read {
        pipelines[r].live_through = pipelines[r].live_through.max(last as i16);
    }
    true
}

/// `gravity_lower::assemble` run here with stub codes: a broken rule is a refusal, not exec's panic (XX000).
pub(super) fn assembles(l: &Lowered, nodes: &[i32], root: i32) {
    gravity_abi::host! {
        #[unwind]
        fn never(_: *mut gravity_abi::Ctx) -> i64 {
            0
        }
    }
    let codes = l
        .descs
        .pipelines
        .iter()
        .map(|_| gravity_program::Code::hand(never))
        .collect(); // alloc: Program
    let Err(p) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(gravity_lower::assemble(l, codes))
    })) else {
        return;
    }; // unwind-ok: c-callback
    if p.is::<types_error::PgError>()
        || p.is::<Box<types_error::PgError>>()
        || p.is::<types_error::PanicExitThread>()
    {
        std::panic::resume_unwind(p);
    }
    let msg = p
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| p.downcast_ref::<&str>().copied())
        .unwrap_or("");
    let at = msg.strip_prefix("pipeline ").and_then(|t| {
        t.split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse::<usize>()
            .ok()
    });
    let node = at.and_then(|i| nodes.get(i).copied()).unwrap_or(root);
    eprintln!("gravity lowerv4: the program's descriptors break assemble's rules (Reason::Bug) node={node}: {msg}");
    crate::admit::refusal::BUGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    crate::admit::refusal::raise(
        node,
        Reason::Bug {
            payload: "the program's pipelines break Program::with_pipelines's rules (logged)",
        },
    );
}
