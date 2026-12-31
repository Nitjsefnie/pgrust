// nodeLimit.c.
#![allow(non_snake_case)]
#![allow(non_camel_case_types)]

use std::rc::Rc;

use ::execexpr::{exec_build_grouping_equal, exec_qual, EvalSlots, ExprState};
use ::executils::{EStateData, EcxtId, ExecSlotId, RetainedTupleCtx};
use ::mcx::{vec_with_capacity_in, PgBox, PgVec};
use ::types_error::{
    PgError, PgResult, ERRCODE_INVALID_ROW_COUNT_IN_LIMIT_CLAUSE,
    ERRCODE_INVALID_ROW_COUNT_IN_RESULT_OFFSET_CLAUSE,
};
use ::types_nodes::plannodes::Limit;
use ::types_nodes::LimitOption;
use ::types_scan::sdir::ScanDirectionIsForward;
use ::types_slot::{SlotData, TupleSlotKind, EXEC_FLAG_MARK};
use ::types_tuple::TupleDescData;

pub fn init_seams() {}

#[inline(always)]
fn cfi() -> PgResult<()> {
    if init_small::globals::InterruptPending() {
        return postgres_seams::check_for_interrupts::call();
    }
    Ok(())
}

#[cfg(test)]
mod tests;

pub trait LimitChild<'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>;
    fn set_tuple_bound(&mut self, tuples_needed: i64);
}

/// execnodes.h LimitStateCond.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitStateCond {
    LIMIT_INITIAL,
    LIMIT_RESCAN,
    LIMIT_EMPTY,
    LIMIT_INWINDOW,
    LIMIT_WINDOWEND_TIES,
    LIMIT_SUBPLANEOF,
    LIMIT_WINDOWEND,
    // LIMIT_WINDOWSTART deleted (backward-execution wave B4): the state was reachable only by
    // walking the window backwards, which the run seam refuses since deletion-prep B1 (C
    // execnodes.h keeps it for the backward arms C retains.
}
use LimitStateCond::*;

pub struct LimitState<'mcx> {
    pub plan: &'mcx Limit<'mcx>,
    pub ps_ExprContext: EcxtId,
    limitOffset: Option<PgBox<'mcx, ExprState<'mcx>>>,
    limitCount: Option<PgBox<'mcx, ExprState<'mcx>>>,
    limitOption: LimitOption,
    offset: i64,
    count: i64,
    noCount: bool,
    pub lstate: LimitStateCond,
    position: i64,
    pub subSlot: Option<ExecSlotId>,
    // WITH TIES: last in-window tuple + the tie-detection equality program
    // (C: last_slot + eqfunction from execTuplesMatchPrepare).
    last_slot: Option<SlotData<'mcx>>,
    // last_slot's image lives here, one at a time (C: the slot's tts_mcxt, pfreed by the next
    // ExecCopySlot.
    last_ctx: Option<RetainedTupleCtx>,
    eq: Option<PgBox<'mcx, ExprState<'mcx>>>,
}

/// `ExecInitLimit` minus child linkage (caller inits the outer child with the unmodified eflags, as
/// C does).
pub fn exec_init_limit<'mcx>(
    node: &'mcx Limit<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
    outer_desc: Option<&Rc<TupleDescData<'static>>>,
) -> PgResult<LimitState<'mcx>> {
    debug_assert!(eflags & EXEC_FLAG_MARK == 0);
    let mcx = estate.es_query_cxt;
    let ps_ExprContext = estate.exec_assign_expr_context();
    let params = estate.param_bind();
    let (mut limitOffset, mut limitCount) =
        ::executils::with_subplan_compile_env(estate, |env| -> PgResult<_> {
            Ok((
                ::execexpr::exec_init_expr_subplans(mcx, node.limitOffset, params, env)?,
                ::execexpr::exec_init_expr_subplans(mcx, node.limitCount, params, env)?,
            ))
        })?;
    for st in [limitOffset.as_mut(), limitCount.as_mut()]
        .into_iter()
        .flatten()
    {
        // C recomputes LIMIT/OFFSET in ps_ExprContext's per-tuple memory;
        // by-ref intermediates ride the armed result mcx.
        // SAFETY: the ExprContext outlives the programs (same estate).
        unsafe { st.arm_result_mcx_raw(estate.ecxt(ps_ExprContext).per_tuple_mcx()) };
    }
    let (last_slot, eq) = if node.limitOption == LimitOption::LIMIT_OPTION_WITH_TIES {
        let desc = outer_desc.expect("WITH TIES requires the outer result type");
        let num_cols = node.uniqNumCols as usize;
        debug_assert!(node.uniqColIdx.len() == num_cols);
        let mut eqfuncoids: PgVec<'mcx, u32> = vec_with_capacity_in(mcx, num_cols)?;
        for &op in node.uniqOperators {
            eqfuncoids.push(lsyscache::get_opcode(op)?);
        }
        let eq = exec_build_grouping_equal(
            mcx,
            desc,
            desc,
            node.uniqColIdx,
            &eqfuncoids,
            node.uniqCollations,
        )?;
        let last_slot =
            exectuples::make_tuple_table_slot(mcx, TupleSlotKind::MinimalTuple, Some(desc.clone()));
        let last_ctx = RetainedTupleCtx::new(mcx, "Limit WITH TIES last tuple")?;
        (Some((last_slot, last_ctx)), Some(eq))
    } else {
        (None, None)
    };
    let (last_slot, last_ctx) = last_slot.unzip();
    Ok(LimitState {
        plan: node,
        ps_ExprContext,
        limitOffset,
        limitCount,
        limitOption: node.limitOption,
        offset: 0,
        count: 0,
        noCount: false,
        lstate: LIMIT_INITIAL,
        position: 0,
        subSlot: None,
        last_slot,
        last_ctx,
        eq,
    })
}

// ExecCopySlot(node->last_slot, slot): retain the boundary tuple for tie comparison.
fn save_last_slot<'mcx>(
    node: &mut LimitState<'mcx>,
    estate: &mut EStateData<'mcx>,
    slot: ExecSlotId,
) -> PgResult<()> {
    let mcx = estate.es_query_cxt;
    let last = node.last_slot.as_mut().expect("WITH TIES has a last slot");
    let last_ctx = node.last_ctx.expect("WITH TIES has a last-tuple context");
    let src = estate.slot_mut(slot);
    last_ctx.copy_slot(last, src, mcx)
}

/// `ExecLimit`.
pub fn exec_limit<'mcx, C: LimitChild<'mcx>>(
    node: &mut LimitState<'mcx>,
    child: &mut C,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    cfi()?;
    debug_assert!(
        ScanDirectionIsForward(estate.es_direction),
        "backward drive below the forward-only run seam (deletion-prep B1)"
    );

    loop {
        match node.lstate {
            LIMIT_INITIAL => {
                recompute_limits(node, child, estate)?;
                continue;
            }
            LIMIT_RESCAN => {
                if node.count <= 0 && !node.noCount {
                    node.lstate = LIMIT_EMPTY;
                    return Ok(None);
                }
                loop {
                    let Some(slot) = child.exec_proc(estate)? else {
                        node.lstate = LIMIT_EMPTY;
                        return Ok(None);
                    };
                    if node.limitOption == LimitOption::LIMIT_OPTION_WITH_TIES
                        && node.position - node.offset == node.count - 1
                    {
                        save_last_slot(node, estate, slot)?;
                    }
                    node.subSlot = Some(slot);
                    node.position += 1;
                    if node.position > node.offset {
                        break;
                    }
                }
                node.lstate = LIMIT_INWINDOW;
                break;
            }
            LIMIT_EMPTY => return Ok(None),
            LIMIT_INWINDOW => {
                if !node.noCount && node.position - node.offset >= node.count {
                    if node.limitOption == LimitOption::LIMIT_OPTION_COUNT {
                        node.lstate = LIMIT_WINDOWEND;
                        return Ok(None);
                    }
                    node.lstate = LIMIT_WINDOWEND_TIES;
                    continue;
                }
                let Some(slot) = child.exec_proc(estate)? else {
                    node.lstate = LIMIT_SUBPLANEOF;
                    return Ok(None);
                };
                if node.limitOption == LimitOption::LIMIT_OPTION_WITH_TIES
                    && node.position - node.offset == node.count - 1
                {
                    save_last_slot(node, estate, slot)?;
                }
                node.subSlot = Some(slot);
                node.position += 1;
                break;
            }
            LIMIT_WINDOWEND_TIES => {
                // Advance until the first row whose ORDER BY keys differ
                // from the retained boundary tuple.
                let Some(slot) = child.exec_proc(estate)? else {
                    node.lstate = LIMIT_SUBPLANEOF;
                    return Ok(None);
                };
                let eq = node.eq.as_mut().expect("WITH TIES has an eq program");
                // SAFETY: the per-tuple context outlives this evaluation and is reset right after
                // (C: ExecQualAndReset.
                unsafe { eq.arm_result_mcx_raw(estate.ecxt(node.ps_ExprContext).per_tuple_mcx()) };
                let last = node.last_slot.as_mut().expect("WITH TIES has a last slot");
                let new_slot = estate.slot_mut(slot);
                let mut slots = EvalSlots {
                    scan: None,
                    inner: Some(&mut *new_slot),
                    outer: Some(last),
                };
                let matched = exec_qual(Some(&mut **eq), &mut slots)?;
                estate.reset_expr_context(node.ps_ExprContext);
                if matched {
                    node.subSlot = Some(slot);
                    node.position += 1;
                    break;
                }
                node.lstate = LIMIT_WINDOWEND;
                return Ok(None);
            }
            LIMIT_SUBPLANEOF | LIMIT_WINDOWEND => return Ok(None),
        }
    }

    debug_assert!(node.subSlot.is_some());
    Ok(node.subSlot)
}

fn eval_limit_expr<'mcx>(
    expr: &mut ExprState<'mcx>,
    estate: &mut EStateData<'mcx>,
    ecxt: EcxtId,
) -> PgResult<::datum::NullableDatum> {
    estate.reset_expr_context(ecxt);
    ::executils::exec_eval_expr_with_subplans(expr, estate, ecxt)
}

/// `recompute_limits` (also the reset path of `ExecReScanLimit`).
pub fn recompute_limits<'mcx, C: LimitChild<'mcx>>(
    node: &mut LimitState<'mcx>,
    child: &mut C,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    let ecxt = node.ps_ExprContext;
    if let Some(expr) = node.limitOffset.as_deref_mut() {
        let val = eval_limit_expr(expr, estate, ecxt)?;
        if val.isnull {
            node.offset = 0;
        } else {
            node.offset = val.value.as_i64();
            if node.offset < 0 {
                return Err(negative_offset());
            }
        }
    } else {
        node.offset = 0;
    }

    if let Some(expr) = node.limitCount.as_deref_mut() {
        let val = eval_limit_expr(expr, estate, ecxt)?;
        if val.isnull {
            node.count = 0;
            node.noCount = true;
        } else {
            node.count = val.value.as_i64();
            if node.count < 0 {
                return Err(negative_limit());
            }
            node.noCount = false;
        }
    } else {
        node.count = 0;
        node.noCount = true;
    }

    node.position = 0;
    node.subSlot = None;
    node.lstate = LIMIT_RESCAN;

    child.set_tuple_bound(compute_tuples_needed(node));
    Ok(())
}

/// `compute_tuples_needed`.
fn compute_tuples_needed(node: &LimitState<'_>) -> i64 {
    if node.noCount || node.limitOption == LimitOption::LIMIT_OPTION_WITH_TIES {
        return -1;
    }
    node.count.wrapping_add(node.offset)
}

pub fn exec_rescan_limit<'mcx, C: LimitChild<'mcx>>(
    node: &mut LimitState<'mcx>,
    child: &mut C,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    recompute_limits(node, child, estate)
}

#[track_caller]
#[cold]
#[inline(never)]
fn negative_offset() -> Box<PgError> {
    Box::new(
        PgError::error("OFFSET must not be negative")
            .with_sqlstate(ERRCODE_INVALID_ROW_COUNT_IN_RESULT_OFFSET_CLAUSE),
    )
}

#[track_caller]
#[cold]
#[inline(never)]
fn negative_limit() -> Box<PgError> {
    Box::new(
        PgError::error("LIMIT must not be negative")
            .with_sqlstate(ERRCODE_INVALID_ROW_COUNT_IN_LIMIT_CLAUSE),
    )
}

/// `ExecEndLimit`.
pub fn exec_end_limit(node: &mut LimitState<'_>) {
    node.limitOffset = None;
    node.limitCount = None;
    if let Some(eq) = node.eq.as_mut() {
        eq.release_frames();
    }
    node.eq = None;
    if let Some(last) = node.last_slot.as_mut() {
        last.base_mut().tts_tupleDescriptor = None;
    }
}

mcx::forget_safe_nodrop!(LimitStateCond);

// Exempt: limitOffset/limitCount/eq are released in exec_end_limit (eq via release_frames),
// last_slot's descriptor likewise.
const _: () = assert!(!core::mem::needs_drop::<LimitOption>());
const _: () = assert!(!core::mem::needs_drop::<Option<RetainedTupleCtx>>());
mcx::forget_safe_struct!(
    LimitState<'_> { plan, ps_ExprContext, offset, count, noCount, lstate,
        position, subSlot; limitOffset, limitCount, limitOption, last_slot, last_ctx, eq },
);
