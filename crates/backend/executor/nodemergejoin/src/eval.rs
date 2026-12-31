//! Merge keys and join quals over the two current tuples (nodeMergejoin.c).

use super::*;

pub(super) fn eval_outer_values<'mcx>(
    node: &mut MergeJoinState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<MJEvalResult> {
    let Some(slot_id) = node.mj_OuterTupleSlot else {
        return Ok(MJEvalResult::EndOfJoin);
    };
    estate.reset_expr_context(node.mj_OuterEContext);
    estate.ecxt_mut(node.mj_OuterEContext).ecxt_outertuple = Some(slot_id);
    let mut result = MJEvalResult::Matchable;
    for i in 0..node.clauses.len() {
        let v = ::executils::exec_eval_expr_with_subplans_outer_slot(
            &mut node.clauses[i].lexpr,
            estate,
            node.mj_OuterEContext,
            slot_id,
        )?;
        node.clauses[i].ldatum = v.value;
        node.clauses[i].lisnull = v.isnull;
        if v.isnull {
            // A fill-outer join must still emit NULL-keyed outers.
            if i == 0 && !node.clauses[0].ssup.ssup_nulls_first && !node.mj_FillOuter {
                result = MJEvalResult::EndOfJoin;
            } else if result == MJEvalResult::Matchable {
                result = MJEvalResult::NonMatchable;
            }
        }
    }
    Ok(result)
}

pub(super) fn eval_inner_values<'mcx>(
    node: &mut MergeJoinState<'mcx>,
    estate: &mut EStateData<'mcx>,
    slot_id: Option<ExecSlotId>,
) -> PgResult<MJEvalResult> {
    let Some(slot_id) = slot_id else {
        return Ok(MJEvalResult::EndOfJoin);
    };
    estate.reset_expr_context(node.mj_InnerEContext);
    estate.ecxt_mut(node.mj_InnerEContext).ecxt_innertuple = Some(slot_id);
    let mut result = MJEvalResult::Matchable;
    for i in 0..node.clauses.len() {
        let v = ::executils::exec_eval_expr_with_subplans_inner_slot(
            &mut node.clauses[i].rexpr,
            estate,
            node.mj_InnerEContext,
            slot_id,
        )?;
        node.clauses[i].rdatum = v.value;
        node.clauses[i].risnull = v.isnull;
        if v.isnull {
            if i == 0 && !node.clauses[0].ssup.ssup_nulls_first && !node.mj_FillInner {
                result = MJEvalResult::EndOfJoin;
            } else if result == MJEvalResult::Matchable {
                result = MJEvalResult::NonMatchable;
            }
        }
    }
    Ok(result)
}

// MJCompare: btree 3-way over the loaded merge keys.
pub(super) fn mj_compare(node: &mut MergeJoinState<'_>, estate: &mut EStateData<'_>) -> i32 {
    estate.reset_expr_context(node.ps_ExprContext);
    let mcx = estate.ecxt(node.ps_ExprContext).per_tuple_mcx();
    let mut result = 0i32;
    let mut nulleqnull = false;
    for c in &node.clauses {
        if c.lisnull && c.risnull {
            nulleqnull = true;
            continue;
        }
        result = apply_sort_comparator_in(mcx, c.ldatum, c.lisnull, c.rdatum, c.risnull, &c.ssup);
        if result != 0 {
            break;
        }
    }
    if result == 0 && (nulleqnull || node.mj_ConstFalseJoin) {
        result = 1;
    }
    result
}

pub(super) fn eval_qual<'mcx>(
    node: &mut MergeJoinState<'mcx>,
    estate: &mut EStateData<'mcx>,
    which: Qual,
) -> PgResult<bool> {
    let inner_id = node.mj_InnerTupleSlot.expect("inner slot set");
    eval_qual_subplan_aware(node, estate, which, inner_id)
}

pub(super) fn eval_qual_with<'mcx>(
    node: &mut MergeJoinState<'mcx>,
    estate: &mut EStateData<'mcx>,
    which: Qual,
    inner_id: ExecSlotId,
) -> PgResult<bool> {
    let outer_id = node.mj_OuterTupleSlot.expect("outer slot set");
    let mut state = match which {
        Qual::Join => node.joinqual.as_deref_mut(),
        Qual::Other => node.otherqual.as_deref_mut(),
    };
    // nodeMergejoin.c:831: quals evaluate in ecxt_per_tuple_memory, reset
    // per call. SAFETY: the per-tuple context object outlives the plan.
    if let Some(q) = state.as_deref_mut() {
        unsafe { q.arm_result_mcx_raw(estate.ecxt(node.ps_ExprContext).per_tuple_mcx()) };
    }
    let table = &mut estate.es_tupleTable[..];
    let [inner, outer] = table
        .get_disjoint_mut([inner_id.0 as usize, outer_id.0 as usize])
        .expect("distinct in-range merge slot ids");
    let mut slots = EvalSlots {
        scan: None,
        inner: Some(inner),
        outer: Some(outer),
    };
    exec_qual(state, &mut slots)
}

#[inline(always)]
pub(super) fn eval_qual_subplan_aware<'mcx>(
    node: &mut MergeJoinState<'mcx>,
    estate: &mut EStateData<'mcx>,
    which: Qual,
    inner_id: ExecSlotId,
) -> PgResult<bool> {
    // C ExecQual(NULL) returns true before any slot access.
    let qual = match which {
        Qual::Join => node.joinqual.as_deref(),
        Qual::Other => node.otherqual.as_deref(),
    };
    let Some(qual) = qual else {
        return Ok(true);
    };
    // Subplan and pending-initplan param quals ride the suspension driver
    // (lazy PARAM_EXEC fetch, C ExecEvalParamExec).
    if qual.has_subplan() || !qual.param_exec_deps().is_empty() {
        let outer_id = node.mj_OuterTupleSlot.expect("outer slot set");
        let ecxt = node.ps_ExprContext;
        {
            let e = estate.ecxt_mut(ecxt);
            e.ecxt_innertuple = Some(inner_id);
            e.ecxt_outertuple = Some(outer_id);
        }
        let state = match which {
            Qual::Join => node.joinqual.as_deref_mut(),
            Qual::Other => node.otherqual.as_deref_mut(),
        };
        return ::executils::exec_qual_with_subplans(state, estate, ecxt);
    }
    eval_qual_with(node, estate, which, inner_id)
}

pub(super) fn project_result<'mcx>(
    node: &mut MergeJoinState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<ExecSlotId> {
    let inner_id = node.mj_InnerTupleSlot.expect("inner slot set");
    project_result_with(node, estate, inner_id)
}

pub(super) fn project_result_with<'mcx>(
    node: &mut MergeJoinState<'mcx>,
    estate: &mut EStateData<'mcx>,
    inner_id: ExecSlotId,
) -> PgResult<ExecSlotId> {
    // Subplan and pending-initplan param projections ride the suspension
    // driver (lazy PARAM_EXEC fetch, C ExecEvalParamExec).
    if node.proj.has_subplan() || !node.proj.param_exec_deps().is_empty() {
        let outer_id = node.mj_OuterTupleSlot.expect("outer slot set");
        let ecxt = node.ps_ExprContext;
        {
            let e = estate.ecxt_mut(ecxt);
            e.ecxt_innertuple = Some(inner_id);
            e.ecxt_outertuple = Some(outer_id);
        }
        let result_id = node.ps_ResultTupleSlot;
        ::executils::exec_project_with_subplans(&mut node.proj, estate, ecxt, result_id)?;
        return Ok(result_id);
    }
    let mcx = estate.es_query_cxt;
    let outer_id = node.mj_OuterTupleSlot.expect("outer slot set");
    let result_id = node.ps_ResultTupleSlot;
    // C ExecProject: the projection allocates in ecxt_per_tuple_memory.
    // SAFETY: the per-tuple context object outlives the plan.
    unsafe {
        node.proj
            .arm_result_mcx_raw(estate.ecxt(node.ps_ExprContext).per_tuple_mcx())
    };
    let table = &mut estate.es_tupleTable[..];
    let [inner, outer, result] = table
        .get_disjoint_mut([
            inner_id.0 as usize,
            outer_id.0 as usize,
            result_id.0 as usize,
        ])
        .expect("distinct in-range merge slot ids");
    let mut slots = EvalSlots {
        scan: None,
        inner: Some(inner),
        outer: Some(outer),
    };
    exec_project_prearmed(&mut node.proj, &mut slots, result, mcx)?;
    Ok(result_id)
}

pub(super) fn mark_inner_tuple<'mcx>(
    node: &mut MergeJoinState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    let mcx = estate.es_query_cxt;
    let src_id = node.mj_InnerTupleSlot.expect("inner slot to mark");
    let dst_id = node.mj_MarkedTupleSlot;
    let table = &mut estate.es_tupleTable[..];
    // Distinct ids: the source is the inner child's slot, never the marked slot itself (after a
    // restore the inner is re-fetched before any new mark), so `src` never lives in mj_MarkedCtx.
    let [dst, src] = table
        .get_disjoint_mut([dst_id.0 as usize, src_id.0 as usize])
        .expect("distinct in-range mark slot ids");
    node.mj_MarkedCtx.copy_slot(dst, src, mcx)
}

// MJFillOuter: null-extended outer emission (otherqual over outer + nulls).
pub(super) fn mj_fill_outer<'mcx>(
    node: &mut MergeJoinState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    let null_inner = node.mj_NullInnerTupleSlot.expect("null inner slot");
    if eval_qual_subplan_aware(node, estate, Qual::Other, null_inner)? {
        return Ok(Some(project_result_with(node, estate, null_inner)?));
    }
    estate.instr_count_filtered2(node.js_instr);
    estate.reset_expr_context(node.ps_ExprContext);
    Ok(None)
}

// MJFillInner: null-extended inner emission (otherqual over nulls + inner).
pub(super) fn mj_fill_inner<'mcx>(
    node: &mut MergeJoinState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    let null_outer = node.mj_NullOuterTupleSlot.expect("null outer slot");
    let saved = node.mj_OuterTupleSlot;
    node.mj_OuterTupleSlot = Some(null_outer);
    let emit = (|| -> PgResult<Option<ExecSlotId>> {
        if eval_qual(node, estate, Qual::Other)? {
            return Ok(Some(project_result(node, estate)?));
        }
        estate.instr_count_filtered2(node.js_instr);
        estate.reset_expr_context(node.ps_ExprContext);
        Ok(None)
    })();
    node.mj_OuterTupleSlot = saved;
    emit
}
