//! Whether a cursor over the statement as written scrolls by default (execAmi.c `ExecSupportsBackwardScan`, asked of the
//! path instead of the plan). A statement rewritten by `standard_planner` (decorrelated, unnested) gets a join where
//! PostgreSQL scans, and a cursor over a join does not scroll: the opener reads this answer beside its own.

use execmain::index_supports_backward_scan;
use types_nodes::NodeTag as T;
use types_pathnodes::{PathId, PathNode};

use crate::run::PlannerRun;

/// shortcut: a subquery's own path (another root) is not walked and counts as one that does not scroll; walk it when a
/// cursor over such a rewritten statement matters.
pub(crate) fn scrolls(run: &PlannerRun<'_>, path: PathId) -> bool {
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
