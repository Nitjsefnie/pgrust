//! The nodes that hold their children here, beside the state of their own crate.

use super::*;

// The outer child lives here (nodesort/nodeagg precedent).
pub struct GatherNode<'mcx> {
    pub state: crate::gather::GatherState<'mcx>,
    pub outer: PgBox<'mcx, PlanStateNode<'mcx>>,
}

pub struct AppendNode<'mcx> {
    pub state: ::nodeappend::AppendState<'mcx>,
    pub substates: ::mcx::PgVec<'mcx, PlanStateNode<'mcx>>,
    /// Original appendplans index per substate (initial pruning skips some).
    pub subplan_origin: ::mcx::PgVec<'mcx, i32>,
    /// C appendplans[i]->chgParam: pending child rescans, applied at the
    /// child's first pull / async request.
    pub pending_chg: ::mcx::PgVec<'mcx, ::types_nodes::bitmapset::Bitmapset<'mcx>>,
}

pub struct MergeAppendNode<'mcx> {
    pub state: ::nodemergeappend::MergeAppendState<'mcx>,
    pub substates: ::mcx::PgVec<'mcx, PlanStateNode<'mcx>>,
    /// Original mergeplans index per substate (initial pruning skips some).
    pub subplan_origin: ::mcx::PgVec<'mcx, i32>,
}

pub struct SubqueryScanNode<'mcx> {
    pub ss: ::execscan::ScanState<'mcx>,
    pub subplan: PgBox<'mcx, PlanStateNode<'mcx>>,
}

impl<'mcx> ::execscan::ScanNode<'mcx> for SubqueryScanNode<'mcx> {
    #[inline(always)]
    fn ss_mut(&mut self) -> &mut ::execscan::ScanState<'mcx> {
        &mut self.ss
    }

    /// `SubqueryRecheck`: nothing to check.
    fn epq_recheck(&mut self, _estate: &mut EStateData<'mcx>, _slot: ExecSlotId) -> PgResult<bool> {
        Ok(true)
    }

    fn scan_next(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<bool> {
        let Some(id) = exec_proc_node(&mut self.subplan, estate)? else {
            return Ok(false);
        };
        self.ss.ss_ScanTupleSlot = id;
        Ok(true)
    }
}

pub struct RecursiveUnionNode<'mcx> {
    pub state: ::noderecursiveunion::RecursiveUnionState<'mcx>,
    pub outer: PlanStateNode<'mcx>,
    pub inner: PlanStateNode<'mcx>,
}

pub struct SetOpNode<'mcx> {
    pub state: ::nodesetop::SetOpState<'mcx>,
    pub outer: PlanStateNode<'mcx>,
    pub inner: PlanStateNode<'mcx>,
    pub outer_chg: ::types_nodes::bitmapset::Bitmapset<'mcx>,
    pub inner_chg: ::types_nodes::bitmapset::Bitmapset<'mcx>,
}

pub struct BitmapHeapPlanState<'mcx> {
    pub scan: ::nodebitmapheapscan::BitmapHeapScanState<'mcx>,
    pub bitmapqual: PlanStateNode<'mcx>,
}

pub struct BitmapCombineState<'mcx> {
    pub substates: ::mcx::PgVec<'mcx, PlanStateNode<'mcx>>,
}

pub struct AggPlanState<'mcx> {
    pub agg: ::nodeagg::AggStateData<'mcx>,
    pub outer: PlanStateNode<'mcx>,
}

pub struct WindowAggNode<'mcx> {
    pub state: ::nodewindowagg::WindowAggStateData<'mcx>,
    pub outer: PlanStateNode<'mcx>,
}

pub struct MaterialNode<'mcx> {
    pub state: ::nodematerial::MaterialState<'mcx>,
    pub outer: PgBox<'mcx, PlanStateNode<'mcx>>,
}

/// ForeignScanState plus C's outerPlanState: the local join subplan a pushed-down foreign join runs
/// for EvalPlanQual rechecks (ForeignPath.fdw_outerpath).
pub struct ForeignScanNode<'mcx> {
    pub state: ::nodeforeignscan::ForeignScanState<'mcx>,
    pub outer: Option<PgBox<'mcx, PlanStateNode<'mcx>>>,
}

pub struct MemoizeNode<'mcx> {
    pub state: ::nodememoize::MemoizeState<'mcx>,
    pub outer: PgBox<'mcx, PlanStateNode<'mcx>>,
    pub outer_chg: ::types_nodes::bitmapset::Bitmapset<'mcx>,
}

pub struct SortNode<'mcx> {
    pub state: ::nodesort::SortState<'mcx>,
    pub outer: PgBox<'mcx, PlanStateNode<'mcx>>,
    pub outer_desc: Option<Rc<TupleDescData<'static>>>,
}

pub struct IncrementalSortNode<'mcx> {
    pub state: ::nodeincrementalsort::IncrementalSortState<'mcx>,
    pub outer: PlanStateNode<'mcx>,
}

pub struct LimitNode<'mcx> {
    pub state: ::nodelimit::LimitState<'mcx>,
    pub outer: PgBox<'mcx, PlanStateNode<'mcx>>,
}

pub struct LockRowsNode<'mcx> {
    pub state: ::nodelockrows::LockRowsState<'mcx>,
    pub outer: PgBox<'mcx, PlanStateNode<'mcx>>,
    pub epq: crate::epq::EpqState<'mcx>,
}

pub struct UniqueNode<'mcx> {
    pub state: ::nodeunique::UniqueState<'mcx>,
    pub outer: PlanStateNode<'mcx>,
}

pub struct GroupNode<'mcx> {
    pub state: ::nodegroup::GroupState<'mcx>,
    pub outer: PlanStateNode<'mcx>,
}

pub struct NestLoopNode<'mcx> {
    pub state: ::nodenestloop::NestLoopState<'mcx>,
    pub outer: PgBox<'mcx, PlanStateNode<'mcx>>,
    pub inner: PgBox<'mcx, PlanStateNode<'mcx>>,
}

pub struct HashSubNode<'mcx> {
    pub state: ::nodehash::HashState<'mcx>,
    pub child: PgBox<'mcx, PlanStateNode<'mcx>>,
}

pub struct HashJoinNode<'mcx> {
    pub state: ::nodehashjoin::HashJoinState<'mcx>,
    pub outer: PgBox<'mcx, PlanStateNode<'mcx>>,
    pub hash: PgBox<'mcx, HashSubNode<'mcx>>,
}

pub struct MergeJoinNode<'mcx> {
    pub state: ::nodemergejoin::MergeJoinState<'mcx>,
    pub outer: PgBox<'mcx, PlanStateNode<'mcx>>,
    pub inner: PgBox<'mcx, PlanStateNode<'mcx>>,
}
