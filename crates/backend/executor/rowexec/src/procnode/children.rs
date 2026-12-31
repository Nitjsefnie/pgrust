//! What a node asks of its child: the traits of the node crates over a plan state (execProcnode.c).

use super::*;

impl<'mcx> ::nodeforeignscan::ForeignScanOuter<'mcx> for PlanStateNode<'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>> {
        exec_proc_node(self, estate)
    }
    fn rescan(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()> {
        crate::execami::exec_re_scan(self, estate)
    }
}

/// The outer subplan under a chgParam rescan (execami exec_re_scan_with_chg).
pub(crate) struct ForeignOuterChg<'a, 'mcx> {
    pub(crate) node: &'a mut PlanStateNode<'mcx>,
    pub(crate) plan: Node<'mcx>,
    pub(crate) chg: &'a ::types_nodes::bitmapset::Bitmapset<'mcx>,
}

impl<'a, 'mcx> ::nodeforeignscan::ForeignScanOuter<'mcx> for ForeignOuterChg<'a, 'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>> {
        exec_proc_node(self.node, estate)
    }
    fn rescan(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()> {
        crate::execami::exec_re_scan_with_chg(self.node, self.plan, estate, self.chg)
    }
}

impl<'mcx> ::nodelimit::LimitChild<'mcx> for PlanStateNode<'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>> {
        exec_proc_node(self, estate)
    }

    fn set_tuple_bound(&mut self, tuples_needed: i64) {
        exec_set_tuple_bound(tuples_needed, self);
    }
}

impl<'mcx> ::nodelockrows::LockRowsChild<'mcx> for PlanStateNode<'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>> {
        exec_proc_node(self, estate)
    }
}

impl<'mcx> ::nodematerial::MaterialChild<'mcx> for PlanStateNode<'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>> {
        exec_proc_node(self, estate)
    }

    fn rescan(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()> {
        crate::execami::exec_re_scan(self, estate)
    }
}

impl<'mcx> ::nodenestloop::NestLoopChild<'mcx> for PlanStateNode<'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>> {
        exec_proc_node(self, estate)
    }

    fn rescan(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()> {
        crate::execami::exec_re_scan(self, estate)
    }

    fn rescan_with_chg(
        &mut self,
        plan: ::types_nodes::Node<'mcx>,
        estate: &mut EStateData<'mcx>,
        chg: &::types_nodes::bitmapset::Bitmapset<'mcx>,
    ) -> PgResult<()> {
        crate::execami::exec_re_scan_with_chg(self, plan, estate, chg)
    }
}

impl<'mcx> ::noderecursiveunion::RuChild<'mcx> for PlanStateNode<'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>> {
        exec_proc_node(self, estate)
    }

    fn rescan_with_chg(
        &mut self,
        plan: ::types_nodes::Node<'mcx>,
        estate: &mut EStateData<'mcx>,
        chg: &::types_nodes::bitmapset::Bitmapset<'mcx>,
    ) -> PgResult<()> {
        crate::execami::exec_re_scan_with_chg(self, plan, estate, chg)
    }
}

impl<'mcx> ::nodememoize::MemoizeChild<'mcx> for PlanStateNode<'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>> {
        exec_proc_node(self, estate)
    }
}

impl<'mcx> ::nodehashjoin::HashJoinOuter<'mcx> for PlanStateNode<'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>> {
        exec_proc_node(self, estate)
    }

    fn rescan(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()> {
        crate::execami::exec_re_scan(self, estate)
    }
}

impl<'mcx> ::nodehash::HashBuildInput<'mcx> for PlanStateNode<'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>> {
        exec_proc_node(self, estate)
    }

    // Fused hash-build page-batch drive: Instrumented children never match,
    // so EXPLAIN ANALYZE keeps the per-tuple drive and its counters.
    fn multi_exec(
        &mut self,
        hs: &mut ::nodehash::HashState<'mcx>,
        estate: &mut EStateData<'mcx>,
    ) -> PgResult<()> {
        ::nodehash::multi_exec_hash(hs, self, estate)
    }
}

impl<'mcx> ::nodemergejoin::MergeJoinOuter<'mcx> for PlanStateNode<'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>> {
        exec_proc_node(self, estate)
    }

    fn rescan(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()> {
        crate::execami::exec_re_scan(self, estate)
    }
}

impl<'mcx> ::nodemergejoin::MergeJoinInner<'mcx> for PlanStateNode<'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>> {
        exec_proc_node(self, estate)
    }

    fn rescan(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()> {
        crate::execami::exec_re_scan(self, estate)
    }

    fn mark_pos(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()> {
        crate::execami::exec_mark_pos(self, estate)
    }

    fn restr_pos(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()> {
        crate::execami::exec_restr_pos(self, estate)
    }
}
