//! Append and MergeAppend with their children (nodeAppend.c, nodeMergeAppend.c).

use super::*;

#[inline(never)]
pub(crate) fn append_arm<'mcx>(
    a: &mut PgBox<'mcx, AppendNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let AppendNode {
        state,
        substates,
        subplan_origin,
        pending_chg,
        ..
    } = &mut **a;
    let plan: &'mcx ::types_nodes::plannodes::Append<'mcx> = state.plan;
    ::nodeappend::exec_append(
        state,
        estate,
        &mut AppendChildrenDriver {
            substates,
            pending_chg,
            subplan_origin,
            subplans: &plan.appendplans,
        },
    )
}

// The host half of nodeappend's AppendAsyncDriver: sync pulls recurse through
// exec_proc_node; async dispatch goes through execasync (execAsync.c).
pub(crate) struct AppendChildrenDriver<'a, 'mcx> {
    pub(crate) substates: &'a mut ::mcx::PgVec<'mcx, PlanStateNode<'mcx>>,
    pub(crate) pending_chg: &'a mut ::mcx::PgVec<'mcx, ::types_nodes::bitmapset::Bitmapset<'mcx>>,
    pub(crate) subplan_origin: &'a ::mcx::PgVec<'mcx, i32>,
    pub(crate) subplans: &'mcx ::types_nodes::NodeList<'mcx>,
}

impl<'a, 'mcx> AppendChildrenDriver<'a, 'mcx> {
    // ExecProcNode's chgParam check for one Append child.
    pub(crate) fn apply_pending(
        &mut self,
        estate: &mut EStateData<'mcx>,
        i: usize,
    ) -> PgResult<()> {
        if self.pending_chg[i].is_empty() {
            return Ok(());
        }
        let chg = core::mem::replace(
            &mut self.pending_chg[i],
            ::types_nodes::bitmapset::Bitmapset::empty(),
        );
        let plan = self.subplans.nth(self.subplan_origin[i] as usize);
        crate::execami::exec_re_scan_with_chg(&mut self.substates[i], plan, estate, &chg)
    }
}

impl<'a, 'mcx> ::nodeappend::AppendAsyncDriver<'mcx> for AppendChildrenDriver<'a, 'mcx> {
    fn fetch_subplan(
        &mut self,
        estate: &mut EStateData<'mcx>,
        i: usize,
    ) -> PgResult<Option<ExecSlotId>> {
        self.apply_pending(estate, i)?;
        exec_proc_node(&mut self.substates[i], estate)
    }
    fn async_request(
        &mut self,
        estate: &mut EStateData<'mcx>,
        areq: &mut ::executils::AsyncRequest,
    ) -> PgResult<()> {
        self.apply_pending(estate, areq.request_index as usize)?;
        crate::execasync::exec_async_request(
            &mut self.substates[areq.request_index as usize],
            estate,
            areq,
        )
    }
    fn async_configure_wait(
        &mut self,
        estate: &mut EStateData<'mcx>,
        areq: &mut ::executils::AsyncRequest,
        wait: &::executils::AsyncWaitCtx,
    ) -> PgResult<()> {
        crate::execasync::exec_async_configure_wait(
            &mut self.substates[areq.request_index as usize],
            estate,
            areq,
            wait,
        )
    }
    fn async_notify(
        &mut self,
        estate: &mut EStateData<'mcx>,
        areq: &mut ::executils::AsyncRequest,
    ) -> PgResult<()> {
        crate::execasync::exec_async_notify(
            &mut self.substates[areq.request_index as usize],
            estate,
            areq,
        )
    }
}

#[inline(never)]
pub(crate) fn merge_append_arm<'mcx>(
    m: &mut PgBox<'mcx, MergeAppendNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let MergeAppendNode {
        state,
        substates,
        subplan_origin: _,
    } = &mut **m;
    ::nodemergeappend::exec_merge_append(state, estate, |e, i| exec_proc_node(&mut substates[i], e))
}
