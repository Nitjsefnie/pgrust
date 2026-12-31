// nodeGroup.c: the copied first tuple of each group feeds the qual and projection as OUTER.
#![allow(non_snake_case)]

use std::rc::Rc;

use ::execexpr::{
    exec_build_grouping_equal, exec_project_prearmed, exec_qual, EvalSlots, ExprState,
};
use ::executils::{EStateData, EcxtId, ExecSlotId, RetainedTupleCtx};
use ::mcx::{vec_with_capacity_in, PgBox, PgVec};
use ::types_error::PgResult;
use ::types_nodes::plannodes::Group;
use ::types_slot::{SlotData, TupleSlotKind, EXEC_FLAG_BACKWARD, EXEC_FLAG_MARK};
use ::types_tuple::TupleDescData;

pub fn init_seams() {}

#[cfg(test)]
mod tests;

pub struct GroupState<'mcx> {
    pub plan: &'mcx Group<'mcx>,
    pub ps_ExprContext: EcxtId,
    pub ps_ResultTupleDesc: Option<Rc<TupleDescData<'static>>>,
    pub ps_ResultTupleSlot: ExecSlotId,
    firsttuple_slot: SlotData<'mcx>,
    first_ctx: RetainedTupleCtx,
    // None when numCols == 0 (every key proved constant): one group.
    eq: Option<PgBox<'mcx, ExprState<'mcx>>>,
    qual: Option<PgBox<'mcx, ExprState<'mcx>>>,
    proj: PgBox<'mcx, ExprState<'mcx>>,
    grp_done: bool,
    have_first: bool,
    // InstrCountFiltered1 target for the HAVING qual (nodeGroup.c:96/149).
    pub instr_idx: Option<u32>,
}

/// `ExecInitGroup` minus child linkage.
pub fn exec_init_group<'mcx>(
    node: &'mcx Group<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
    outer_desc: &Rc<TupleDescData<'static>>,
    result_desc: Rc<TupleDescData<'static>>,
    qual: Option<PgBox<'mcx, ExprState<'mcx>>>,
    proj: PgBox<'mcx, ExprState<'mcx>>,
) -> PgResult<GroupState<'mcx>> {
    debug_assert!(eflags & (EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK) == 0);
    let mcx = estate.es_query_cxt;
    let ps_ExprContext = estate.exec_assign_expr_context();
    let ps_ResultTupleSlot =
        estate.exec_init_extra_tuple_slot(Some(result_desc.clone()), TupleSlotKind::Virtual);

    let num_cols = node.numCols as usize;
    debug_assert!(node.grpColIdx.len() == num_cols);
    let eq = if num_cols > 0 {
        let mut eqfuncoids: PgVec<'mcx, u32> = vec_with_capacity_in(mcx, num_cols)?;
        for &op in node.grpOperators {
            eqfuncoids.push(lsyscache::get_opcode(op)?);
        }
        Some(exec_build_grouping_equal(
            mcx,
            outer_desc,
            outer_desc,
            node.grpColIdx,
            &eqfuncoids,
            node.grpCollations,
        )?)
    } else {
        None
    };
    let firsttuple_slot = exectuples::make_tuple_table_slot(
        mcx,
        TupleSlotKind::MinimalTuple,
        Some(outer_desc.clone()),
    );
    let first_ctx = RetainedTupleCtx::new(mcx, "Group first tuple")?;
    Ok(GroupState {
        plan: node,
        ps_ExprContext,
        ps_ResultTupleDesc: Some(result_desc),
        ps_ResultTupleSlot,
        firsttuple_slot,
        first_ctx,
        eq,
        qual,
        proj,
        grp_done: false,
        have_first: false,
        instr_idx: None,
    })
}

pub fn exec_group<'mcx, F>(
    node: &mut GroupState<'mcx>,
    estate: &mut EStateData<'mcx>,
    mut fetch_outer: F,
) -> PgResult<Option<ExecSlotId>>
where
    F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
{
    group_cfi()?;
    if node.grp_done {
        return Ok(None);
    }
    loop {
        let Some(outer_id) = fetch_outer(estate)? else {
            group_eof(node);
            return Ok(None);
        };
        if let Some(result) = group_feed(node, estate, outer_id)? {
            return Ok(Some(result));
        }
    }
}

fn group_cfi() -> PgResult<()> {
    if init_small::globals::InterruptPending() {
        postgres_seams::check_for_interrupts::call()?;
    }
    Ok(())
}

/// One incoming (sorted) outer tuple — `exec_group`'s per-tuple body.
fn group_feed<'mcx>(
    node: &mut GroupState<'mcx>,
    estate: &mut EStateData<'mcx>,
    outer_id: ExecSlotId,
) -> PgResult<Option<ExecSlotId>> {
    if node.have_first {
        let Some(eq) = node.eq.as_mut() else {
            // Zero grouping columns: the whole input is one group.
            return Ok(None);
        };
        // SAFETY: per-tuple context outlives the eval.
        unsafe { eq.arm_result_mcx_raw(estate.ecxt(node.ps_ExprContext).per_tuple_mcx()) };
        estate.reset_expr_context(node.ps_ExprContext);
        let outer_slot = estate.slot_mut(outer_id);
        let mut slots = EvalSlots {
            scan: None,
            inner: Some(&mut node.firsttuple_slot),
            outer: Some(&mut *outer_slot),
        };
        if exec_qual(Some(eq), &mut slots)? {
            return Ok(None);
        }
    }
    node.store_first(estate, outer_id)?;
    if node.check_qual(estate)? {
        return node.project(estate);
    }
    estate.instr_count_filtered1(node.instr_idx);
    Ok(None)
}

/// `exec_group`'s child-exhausted arm: mark the node drained (no slot clearing.
fn group_eof(node: &mut GroupState<'_>) {
    node.grp_done = true;
}

impl<'mcx> GroupState<'mcx> {
    fn store_first(&mut self, estate: &mut EStateData<'mcx>, outer_id: ExecSlotId) -> PgResult<()> {
        let mcx = estate.es_query_cxt;
        let outer_slot = estate.slot_mut(outer_id);
        self.first_ctx
            .copy_slot(&mut self.firsttuple_slot, outer_slot, mcx)?;
        self.have_first = true;
        Ok(())
    }

    fn check_qual(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<bool> {
        if self
            .qual
            .as_deref()
            .is_some_and(|q| q.has_subplan() || !q.param_exec_deps().is_empty())
        {
            return ::executils::exec_qual_with_subplans_outer(
                self.qual.as_deref_mut(),
                &mut self.firsttuple_slot,
                estate,
                self.ps_ExprContext,
            );
        }
        if let Some(q) = self.qual.as_deref_mut() {
            // SAFETY: per-tuple context outlives the eval (C ExecQual).
            unsafe { q.arm_result_mcx_raw(estate.ecxt(self.ps_ExprContext).per_tuple_mcx()) };
        }
        let mut slots = EvalSlots {
            scan: None,
            inner: None,
            outer: Some(&mut self.firsttuple_slot),
        };
        exec_qual(self.qual.as_deref_mut(), &mut slots)
    }

    fn project(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>> {
        if self.proj.has_subplan() || !self.proj.param_exec_deps().is_empty() {
            ::executils::exec_project_with_subplans_outer(
                &mut self.proj,
                &mut self.firsttuple_slot,
                estate,
                self.ps_ExprContext,
                self.ps_ResultTupleSlot,
            )?;
            return Ok(Some(self.ps_ResultTupleSlot));
        }
        let mcx = estate.es_query_cxt;
        // SAFETY: per-tuple context outlives the eval.
        unsafe {
            self.proj
                .arm_result_mcx_raw(estate.ecxt(self.ps_ExprContext).per_tuple_mcx())
        };
        let result_slot = estate.slot_mut(self.ps_ResultTupleSlot);
        let mut slots = EvalSlots {
            scan: None,
            inner: None,
            outer: Some(&mut self.firsttuple_slot),
        };
        exec_project_prearmed(&mut self.proj, &mut slots, result_slot, mcx)?;
        Ok(Some(self.ps_ResultTupleSlot))
    }
}

/// `ExecEndGroup` node-local half; the caller ends the outer child.
pub fn exec_end_group(node: &mut GroupState<'_>) {
    node.firsttuple_slot.base_mut().tts_tupleDescriptor = None;
    if let Some(eq) = node.eq.as_mut() {
        eq.release_frames();
    }
    if let Some(q) = node.qual.as_mut() {
        q.release_frames();
    }
    node.proj.release_frames();
    node.qual = None;
    node.ps_ResultTupleDesc = None;
}

/// `ExecReScanGroup`; the caller rescans the outer child.
pub fn exec_rescan_group<'mcx>(node: &mut GroupState<'mcx>, estate: &mut EStateData<'mcx>) {
    node.grp_done = false;
    node.have_first = false;
    // The projected result slot may point by-ref into the retained image:
    // unhook it before the image goes.
    let mcx = estate.es_query_cxt;
    exectuples::exec_clear_tuple(estate.slot_mut(node.ps_ResultTupleSlot), mcx);
    node.first_ctx.clear_slot(&mut node.firsttuple_slot);
}

// Exempt: all released in exec_end_group (eq/qual/proj via release_frames).
mcx::forget_safe_struct!(
    GroupState<'_> { plan, ps_ExprContext, ps_ResultTupleSlot, grp_done, have_first, instr_idx,
        first_ctx;
        ps_ResultTupleDesc, firsttuple_slot, eq, qual, proj },
);
