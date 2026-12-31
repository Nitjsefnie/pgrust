//! Expressions of a window node, and final functions called (nodeWindowAgg.c).

use super::*;

#[inline]
pub(crate) fn expr_needs_driver(et: &ExprState<'_>) -> bool {
    et.has_subplan() || !et.param_exec_deps().is_empty()
}

pub(super) fn eval_offset_expr<'mcx>(
    state: &mut ExprState<'mcx>,
    estate: &mut EStateData<'mcx>,
    ecxt: EcxtId,
) -> PgResult<NullableDatum> {
    if expr_needs_driver(state) {
        ::executils::exec_eval_expr_with_subplans(state, estate, ecxt)
    } else {
        let mut slots = EvalSlots::default();
        exec_eval_expr(state, &mut slots)
    }
}

pub(crate) fn exec_qual_inner_outer_id<'mcx>(
    state: &mut ExprState<'mcx>,
    estate: &mut EStateData<'mcx>,
    ecxt: EcxtId,
    outer_id: ExecSlotId,
    inner: &mut SlotData<'mcx>,
) -> PgResult<bool> {
    let mut resume = None;
    loop {
        let outcome = {
            let r = resume.take();
            let outer = estate.slot_mut(outer_id);
            let mut slots = EvalSlots {
                scan: None,
                inner: Some(&mut *inner),
                outer: Some(outer),
            };
            exec_qual_outcome(state, &mut slots, r)?
        };
        match outcome {
            QualOutcome::Done(b) => return Ok(b),
            QualOutcome::Suspended(s) => {
                let r = match s.kind {
                    SuspendKind::ParamExec(pid) => {
                        ::executils::exec_set_param_plan(estate, pid)?;
                        NullableDatum::null()
                    }
                    SuspendKind::SubPlan(ss) => ::executils::run_subplan_eval(ss, estate, ecxt)?,
                };
                resume = Some(s.resume_with(r));
            }
        }
    }
}

pub(super) fn exec_qual_two_slots<'mcx>(
    state: &mut ExprState<'mcx>,
    estate: &mut EStateData<'mcx>,
    ecxt: EcxtId,
    outer: &mut SlotData<'mcx>,
    inner: &mut SlotData<'mcx>,
) -> PgResult<bool> {
    let mut resume = None;
    loop {
        let outcome = {
            let r = resume.take();
            let mut slots = EvalSlots {
                scan: None,
                inner: Some(&mut *inner),
                outer: Some(&mut *outer),
            };
            exec_qual_outcome(state, &mut slots, r)?
        };
        match outcome {
            QualOutcome::Done(b) => return Ok(b),
            QualOutcome::Suspended(s) => {
                let r = match s.kind {
                    SuspendKind::ParamExec(pid) => {
                        ::executils::exec_set_param_plan(estate, pid)?;
                        NullableDatum::null()
                    }
                    SuspendKind::SubPlan(ss) => ::executils::run_subplan_eval(ss, estate, ecxt)?,
                };
                resume = Some(s.resume_with(r));
            }
        }
    }
}

pub(super) fn exec_window_result_qual<'mcx>(
    state: Option<&mut ExprState<'mcx>>,
    estate: &mut EStateData<'mcx>,
    ecxt: EcxtId,
    result_id: ExecSlotId,
    scan_slot: &mut SlotData<'mcx>,
) -> PgResult<bool> {
    let Some(state) = state else {
        return Ok(true);
    };
    if !expr_needs_driver(state) {
        let result_slot = estate.slot_mut(result_id);
        let mut slots = EvalSlots {
            scan: Some(result_slot),
            inner: None,
            outer: Some(scan_slot),
        };
        return exec_qual(Some(state), &mut slots);
    }
    let mut resume = None;
    loop {
        let outcome = {
            let r = resume.take();
            let result_slot = estate.slot_mut(result_id);
            let mut slots = EvalSlots {
                scan: Some(result_slot),
                inner: None,
                outer: Some(&mut *scan_slot),
            };
            exec_qual_outcome(state, &mut slots, r)?
        };
        match outcome {
            QualOutcome::Done(b) => return Ok(b),
            QualOutcome::Suspended(s) => {
                let r = match s.kind {
                    SuspendKind::ParamExec(pid) => {
                        ::executils::exec_set_param_plan(estate, pid)?;
                        NullableDatum::null()
                    }
                    SuspendKind::SubPlan(ss) => ::executils::run_subplan_eval(ss, estate, ecxt)?,
                };
                resume = Some(s.resume_with(r));
            }
        }
    }
}

// finalize_windowaggregate (nodeWindowAgg.c:597), the finalfn call shared by
// the default-frame and framed finalizers: LOCAL_FCINFO(fcinfo,
// FUNC_MAX_ARGS) in C, since numFinalArgs = numArguments + 1 under
// FINALFUNC_EXTRA; the extra slots stay NULL.
pub(super) fn call_window_finalfn(
    flinfo: &mut FmgrInfo,
    num_final_args: usize,
    collation: Oid,
    context: FmNodePtr,
    per_tuple: ::mcx::Mcx<'_>,
    trans: NullableDatum,
) -> PgResult<NullableDatum> {
    if num_final_args <= WIN_SMALL_FCINFO {
        call_window_finalfn_n::<WIN_SMALL_FCINFO>(
            flinfo,
            num_final_args,
            collation,
            context,
            per_tuple,
            trans,
        )
    } else {
        call_window_finalfn_n::<{ ::types_core::FUNC_MAX_ARGS }>(
            flinfo,
            num_final_args,
            collation,
            context,
            per_tuple,
            trans,
        )
    }
}

pub(super) fn call_window_finalfn_n<const N: usize>(
    flinfo: &mut FmgrInfo,
    num_final_args: usize,
    collation: Oid,
    context: FmNodePtr,
    per_tuple: ::mcx::Mcx<'_>,
    trans: NullableDatum,
) -> PgResult<NullableDatum> {
    debug_assert!(num_final_args <= N);
    // fresh() leaves every argument slot NULL, as C sets the extra ones.
    let mut fcinfo = LocalFcinfo::<N>::fresh(collation);
    fcinfo.nargs = num_final_args as i16;
    fcinfo.context = context;
    // SAFETY: the per-tuple context outlives this call.
    unsafe { fcinfo.set_result_mcx(per_tuple) };
    fcinfo.args[0] = trans;
    let anynull = trans.isnull || num_final_args > 1;
    if flinfo.fn_strict && anynull {
        return Ok(NullableDatum::null());
    }
    let v = flinfo.invoke(&mut fcinfo)?;
    Ok(NullableDatum {
        value: v,
        isnull: fcinfo.isnull,
    })
}
