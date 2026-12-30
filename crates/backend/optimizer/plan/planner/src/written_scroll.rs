//! What the plan of the statement as written lets a cursor do, asked of the path instead of the plan: whether it scrolls
//! by default (execAmi.c `ExecSupportsBackwardScan`) and the scan WHERE CURRENT OF names (execCurrent.c
//! `search_plan_tree`). A statement rewritten by `standard_planner` (decorrelated, unnested) gets a join where PostgreSQL
//! scans, over which a cursor would neither scroll nor name a row: the readers of a cursor take these answers beside
//! their own.

use execmain::index_supports_backward_scan;
use types_nodes::as_written::AsWritten;
use types_nodes::NodeTag as T;
use types_pathnodes::{PathId, PathNode};

use crate::run::PlannerRun;

/// `rels`: the length of the statement's range table before planning, whose indexes the rewritten forms keep.
pub(crate) fn as_written(
    rewritten: bool,
    run: &PlannerRun<'_>,
    path: PathId,
    rels: usize,
) -> AsWritten {
    if !rewritten {
        return AsWritten::default();
    }
    let rel = scan(run, path).filter(|&r| r as usize <= rels);
    AsWritten {
        scrolls: scrolls(run, path),
        scan: rel.unwrap_or(0),
    }
}

/// The base relation whose scan makes every row of `path`, one row each.
/// shortcut: an Append (a partitioned table, inheritance) names none, so WHERE CURRENT OF stays refused there; name its
/// children when a cursor over such a rewritten statement matters.
fn scan(run: &PlannerRun<'_>, path: PathId) -> Option<u32> {
    let node = run.root.path(path);
    match node {
        PathNode::Path(p)
            if ![T::T_SeqScan, T::T_SampleScan]
                .map(|t| t as u16)
                .contains(&p.pathtype) =>
        {
            None
        }
        PathNode::Path(_)
        | PathNode::IndexPath(_)
        | PathNode::BitmapHeapPath(_)
        | PathNode::TidPath(_)
        | PathNode::TidRangePath(_) => Some(run.root.rel(node.base().parent).relid),
        PathNode::ProjectionPath(p) => scan(run, p.subpath?),
        PathNode::LimitPath(p) => scan(run, p.subpath?),
        _ => None,
    }
}

/// shortcut: a subquery's own path (another root) is not walked and counts as one that does not scroll; walk it when a
/// cursor over such a rewritten statement matters.
fn scrolls(run: &PlannerRun<'_>, path: PathId) -> bool {
    let node = run.root.path(path);
    if node.base().parallel_aware {
        return false;
    }
    let below = |p: Option<PathId>| p.is_some_and(|p| scrolls(run, p));
    match node {
        PathNode::Path(p) => [
            T::T_SeqScan,
            T::T_FunctionScan,
            T::T_ValuesScan,
            T::T_CteScan,
        ]
        .map(|t| t as u16)
        .contains(&p.pathtype),
        PathNode::IndexPath(p) => p
            .indexinfo
            .is_some_and(|i| index_supports_backward_scan(i.indexoid)),
        PathNode::TidPath(_)
        | PathNode::TidRangePath(_)
        | PathNode::MaterialPath(_)
        | PathNode::SortPath(_) => true,
        PathNode::ProjectionPath(p) => below(p.subpath),
        PathNode::LimitPath(p) => below(p.subpath),
        PathNode::LockRowsPath(p) => below(p.subpath),
        PathNode::AppendPath(p) => p.subpaths.iter().all(|&s| scrolls(run, s)),
        _ => false,
    }
}
