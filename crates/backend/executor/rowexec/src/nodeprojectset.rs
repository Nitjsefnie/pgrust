// nodeProjectSet.c + execSRF.c's ExecMakeFunctionResultSet half (set-returning operators are loud).

mod srf;
use srf::*;

use std::ptr::NonNull;
use std::rc::Rc;

use ::datum::{Datum, NullableDatum};
use ::execexpr::{exec_eval_expr, exec_init_expr_subplans, ExprState};
use ::executils::{EStateData, EcxtId, ExecSlotId};
use ::mcx::{alloc_in, Mcx, MemoryContext, PgBox, PgVec};
use ::types_error::{
    PgError, PgResult, ERRCODE_DATATYPE_MISMATCH, ERRCODE_E_R_I_E_SRF_PROTOCOL_VIOLATED,
    ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INSUFFICIENT_PRIVILEGE, ERRCODE_TOO_MANY_ARGUMENTS,
};
use ::types_fmgr::{
    ExprDoneCond, FmgrInfo, LocalFcinfo, ReturnSetInfo, SFRM_Materialize, SFRM_ValuePerCall,
    SetFunctionReturnMode, TRACK_FUNC_ALL,
};
use ::types_nodes::plannodes::ProjectSet;
use ::types_slot::{TupleSlotKind, EXEC_FLAG_BACKWARD, EXEC_FLAG_MARK};

use crate::procnode::{
    exec_end_node, exec_init_node, exec_proc_node, with_eval_slots, PlanStateBase, PlanStateNode,
};
use ::execmain::exec_type_from_tl;

const PROJECT_SET_FCINFO_ARGS: usize = types_core::FUNC_MAX_ARGS;

// SetExprState.
struct SrfElem<'mcx> {
    flinfo: FmgrInfo,
    args: PgVec<'mcx, PgBox<'mcx, ExprState<'mcx>>>,
    fcinfo: LocalFcinfo<PROJECT_SET_FCINFO_ARGS>,
    rsinfo: ReturnSetInfo,
    args_valid: bool,
    result_desc: Option<Rc<::types_tuple::TupleDescData<'mcx>>>,
    returns_tuple: bool,
    result_slot: Option<::types_slot::SlotData<'mcx>>,
    result_store: Option<::tuplestore::Tuplestore>,
}

// One a target entry: the difference in size is not worth a box.
#[allow(clippy::large_enum_variant)]
enum Elem<'mcx> {
    Srf(SrfElem<'mcx>),
    Scalar(PgBox<'mcx, ExprState<'mcx>>),
}

pub struct ProjectSetState<'mcx> {
    pub ps: PlanStateBase<'mcx>,
    pub outer: PgBox<'mcx, PlanStateNode<'mcx>>,
    elems: PgVec<'mcx, Elem<'mcx>>,
    elemdone: PgVec<'mcx, ExprDoneCond>,
    pending_srf_tuples: bool,
    arg_ecxt: EcxtId,
}

/// `ExecInitProjectSet` (nodeProjectSet.c) + `ExecInitFunctionResultSet` (execSRF.c).
pub fn exec_init_project_set<'mcx>(
    node: &'mcx ProjectSet<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<ProjectSetState<'mcx>> {
    debug_assert!(eflags & (EXEC_FLAG_MARK | EXEC_FLAG_BACKWARD) == 0);
    debug_assert!(node.plan.righttree.is_none());
    debug_assert!(node.plan.qual.is_nil());
    let mcx = estate.es_query_cxt;
    let ecxt = estate.exec_assign_expr_context();
    let arg_ecxt = estate.exec_assign_expr_context();
    let outer =
        exec_init_node(node.plan.lefttree, estate, eflags)?.expect("ProjectSet has an outer plan");

    let desc = exec_type_from_tl(&node.plan.targetlist)?;
    let slot = estate.exec_init_extra_tuple_slot(Some(desc.clone()), TupleSlotKind::Virtual);

    let params = estate.param_bind();
    let (mut elems, elemdone) =
        ::executils::with_subplan_compile_env(estate, |env| -> PgResult<_> {
            let mut elems: PgVec<'mcx, Elem<'mcx>> = PgVec::new_in(mcx);
            let mut elemdone: PgVec<'mcx, ExprDoneCond> = PgVec::new_in(mcx);
            for tle_node in &node.plan.targetlist {
                let tle = tle_node
                    .as_target_entry()
                    .expect("targetlist cell is a TargetEntry");
                let expr = tle.expr;
                let srf_parts = if let Some(fe) = expr.as_func_expr() {
                    fe.funcretset
                        .then_some((fe.funcid, &fe.args, fe.inputcollid))
                } else if let Some(oe) = expr.as_op_expr() {
                    oe.opretset
                        .then_some((oe.opfuncid, &oe.args, oe.inputcollid))
                } else {
                    None
                };
                let elem =
                    match srf_parts {
                        Some((srf_funcid, srf_args, srf_inputcollid)) => {
                            let mut args: PgVec<'mcx, PgBox<'mcx, ExprState<'mcx>>> =
                                PgVec::new_in(mcx);
                            for arg in srf_args {
                                let state = exec_init_expr_subplans(mcx, Some(arg), params, env)?
                                    .expect("non-NULL arg expression");
                                args.push(state);
                            }
                            init_sexpr_acl(mcx, srf_funcid)?;
                            // execSRF.c:707 init_sexpr: InvokeFunctionExecuteHook(foid).
                            ::objectaccess::InvokeFunctionExecuteHook(srf_funcid)?;
                            if srf_args.len() > types_core::FUNC_MAX_ARGS {
                                return Err(too_many_args());
                            }
                            let mut flinfo = fmgr_core::fmgr_info(srf_funcid)?;
                            // C init_sexpr: fmgr_info_set_expr.
                            flinfo.fn_expr = Some(::execexpr::erase_fn_expr(mcx, expr)?);
                            debug_assert!(flinfo.fn_retset);
                            let mut fcinfo =
                                LocalFcinfo::<PROJECT_SET_FCINFO_ARGS>::new(srf_inputcollid);
                            fcinfo.nargs = srf_args.len() as i16;
                            let resolved = funcapi::get_expr_result_type(mcx, Some(expr))?;
                            let (result_desc, returns_tuple) = match resolved.class {
                        funcapi::TypeFuncClass::Composite
                        | funcapi::TypeFuncClass::CompositeDomain => (
                            Some(Rc::new(resolved.result_tuple_desc.unwrap_or_else(|| {
                                panic!("init_sexpr (execSRF.c): composite result without tupdesc")
                            }))),
                            true,
                        ),
                        funcapi::TypeFuncClass::Scalar => {
                            let mut d = tupdesc::CreateTemplateTupleDesc(mcx, 1)?;
                            tupdesc::TupleDescInitEntry(
                                &mut d,
                                1,
                                None,
                                resolved.result_type_id,
                                -1,
                                0,
                            )?;
                            tupdesc::TupleDescInitEntryCollation(
                                &mut d,
                                1,
                                ::execscan::expr_collation(expr),
                            );
                            (Some(Rc::new(d)), false)
                        }
                        // C funcReturnsTuple: RECORD is a rowtype.
                        funcapi::TypeFuncClass::Record => (None, true),
                        _ => (None, false),
                    };
                            let result_slot = result_desc.as_ref().map(|d| {
                                ::exectuples::make_tuple_table_slot(
                                    mcx,
                                    TupleSlotKind::MinimalTuple,
                                    Some(d.clone()),
                                )
                            });
                            Elem::Srf(SrfElem {
                                flinfo,
                                args,
                                fcinfo,
                                rsinfo: ReturnSetInfo::new(SFRM_ValuePerCall | SFRM_Materialize),
                                args_valid: false,
                                result_desc,
                                returns_tuple,
                                result_slot,
                                result_store: None,
                            })
                        }
                        _ => Elem::Scalar(
                            exec_init_expr_subplans(mcx, Some(expr), params, env)?
                                .expect("non-NULL tlist expression"),
                        ),
                    };
                elems.push(elem);
                elemdone.push(ExprDoneCond::ExprSingleResult);
            }
            Ok((elems, elemdone))
        })?;
    let arg_mcx = estate.ecxt(arg_ecxt).per_tuple_mcx();
    for elem in elems.iter_mut() {
        if let Elem::Srf(srf) = elem {
            for arg in srf.args.iter_mut() {
                // SAFETY: the arg context object outlives the plan (reset-only).
                unsafe { arg.arm_result_mcx_raw(arg_mcx) };
            }
        }
    }

    Ok(ProjectSetState {
        ps: PlanStateBase {
            plan: &node.plan,
            ps_ExprContext: Some(ecxt),
            ps_ResultTupleDesc: Some(desc),
            ps_ResultTupleSlot: Some(slot),
            ps_ProjInfo: None,
            qual: None,
        },
        outer: alloc_in(mcx, outer)?,
        elems,
        elemdone,
        pending_srf_tuples: false,
        arg_ecxt,
    })
}

/// `ExecProjectSet` (nodeProjectSet.c).
pub fn exec_project_set<'mcx>(
    node: &mut ProjectSetState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    crate::cfi()?;
    let ecxt = node
        .ps
        .ps_ExprContext
        .expect("ProjectSetState without ExprContext");
    estate.reset_expr_context(ecxt);

    let (mut view, outer) = project_set_split(node);
    if view.pending() {
        if let Some(slot) = view.resume_expansion(estate)? {
            return Ok(Some(slot));
        }
    }

    loop {
        let Some(outer_slot) = exec_proc_node(outer, estate)? else {
            return Ok(None);
        };
        if let Some(slot) = view.accept(estate, outer_slot)? {
            return Ok(Some(slot));
        }
    }
}

/// Split a ProjectSetState into (op view, child node).
fn project_set_split<'a, 'mcx>(
    node: &'a mut ProjectSetState<'mcx>,
) -> (
    LaneProjectSet<'a, 'mcx>,
    &'a mut PgBox<'mcx, PlanStateNode<'mcx>>,
) {
    let ProjectSetState {
        ps,
        outer,
        elems,
        elemdone,
        pending_srf_tuples,
        arg_ecxt,
    } = node;
    (
        LaneProjectSet {
            base: ps,
            elems,
            elemdone,
            pending: pending_srf_tuples,
            arg_ecxt: *arg_ecxt,
        },
        outer,
    )
}

/// The disjoint-borrow op view (everything but `outer`).
pub(crate) struct LaneProjectSet<'a, 'mcx> {
    base: &'a mut PlanStateBase<'mcx>,
    elems: &'a mut PgVec<'mcx, Elem<'mcx>>,
    elemdone: &'a mut PgVec<'mcx, ExprDoneCond>,
    pending: &'a mut bool,
    arg_ecxt: EcxtId,
}

impl<'mcx> LaneProjectSet<'_, 'mcx> {
    /// C's `pending_srf_tuples` — a half-emitted expansion exists.
    pub(crate) fn pending(&self) -> bool {
        *self.pending
    }

    /// `exec_project_set`'s loop body over ONE staged child row: set `ecxt_outertuple`,
    /// `ExecProjectSRF(continuing=false)`.
    pub(crate) fn accept(
        &mut self,
        estate: &mut EStateData<'mcx>,
        outer: ExecSlotId,
    ) -> PgResult<Option<ExecSlotId>> {
        let ecxt = self
            .base
            .ps_ExprContext
            .expect("ProjectSetState without ExprContext");
        estate.ecxt_mut(ecxt).ecxt_outertuple = Some(outer);
        estate.reset_expr_context(self.arg_ecxt);
        if exec_project_srf(self, estate, false)? {
            return Ok(self.base.ps_ResultTupleSlot);
        }
        estate.reset_expr_context(ecxt);
        Ok(None)
    }

    /// `exec_project_set`'s continuing arm: `ExecProjectSRF(continuing=true)` after the caller's
    /// per-call prologue reset (= the entry reset of C's continuing call).
    pub(crate) fn resume_expansion(
        &mut self,
        estate: &mut EStateData<'mcx>,
    ) -> PgResult<Option<ExecSlotId>> {
        debug_assert!(*self.pending);
        if exec_project_srf(self, estate, true)? {
            return Ok(self.base.ps_ResultTupleSlot);
        }
        Ok(None)
    }
}

/// C ExecEvalExpr over one ProjectSet tlist/arg program.
fn eval_in_ecxt<'mcx>(
    state: &mut ExprState<'mcx>,
    estate: &mut EStateData<'mcx>,
    ecxt: EcxtId,
    arm_per_tuple: Option<Mcx<'_>>,
) -> PgResult<NullableDatum> {
    if let Some(per_tuple) = arm_per_tuple {
        // SAFETY: per-tuple context outlives this row's datums — consumed before the next reset
        // (nodeagg precedent).
        unsafe { state.arm_result_mcx_raw(per_tuple) };
    }
    if state.has_subplan() || !state.param_exec_deps().is_empty() {
        ::executils::exec_eval_expr_with_subplans(state, estate, ecxt)
    } else {
        with_eval_slots(estate, ecxt, None, |slots, _, _| {
            exec_eval_expr(state, slots)
        })
    }
}

/// `ExecEndProjectSet` (nodeProjectSet.c).
pub fn exec_end_project_set<'mcx>(
    node: &mut ProjectSetState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    shutdown_srf_elems(node)?;
    exec_end_node(&mut node.outer, estate)
}

// ShutdownExprContext(isCommit=true) for callbacks the callee planted via rsinfo.srf_shutdown.
fn shutdown_srf_elems(node: &mut ProjectSetState<'_>) -> PgResult<()> {
    for elem in node.elems.iter_mut().rev() {
        if let Elem::Srf(srf) = elem {
            if let Some(f) = srf.rsinfo.srf_shutdown.take() {
                f(&mut srf.flinfo)?;
            }
        }
    }
    Ok(())
}

/// `ExecReScanProjectSet` (nodeProjectSet.c).
pub fn exec_re_scan_project_set_local(node: &mut ProjectSetState<'_>) -> PgResult<()> {
    shutdown_srf_elems(node)?;
    node.pending_srf_tuples = false;
    let ProjectSetState {
        elems, elemdone, ..
    } = node;
    for (i, elem) in elems.iter_mut().enumerate() {
        if let Elem::Srf(srf) = elem {
            srf.args_valid = false;
            srf.flinfo.fn_extra = None;
            srf.release_store();
            elemdone[i] = ExprDoneCond::ExprSingleResult;
        }
    }
    Ok(())
}

pub(crate) fn release_project_set(node: &mut ProjectSetState<'_>) {
    node.elems.clear();
}

// Exempt: elems (compiled ExprStates + FmgrInfo fn_extra Boxes) released in release_owned.
::mcx::forget_safe_struct!(
    ProjectSetState<'_> { ps, outer, pending_srf_tuples, arg_ecxt; elems, elemdone },
);
