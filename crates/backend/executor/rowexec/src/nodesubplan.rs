//! nodeSubplan.c

mod initplan;
pub(crate) use initplan::*;
mod hashed;
pub(crate) use hashed::*;
mod scan;
pub(crate) use scan::*;
mod init;
pub(crate) use init::*;

use core::ptr::NonNull;
use std::rc::Rc;

use ::datum as Datum_crate;
use ::datum::NullableDatum;
use ::execexpr::{exec_project, ExprState};
use ::executils::{EStateData, EcxtId, ExecSlotId, SubplanStateCell};
use ::mcx::{Mcx, PgBox, PgVec};
use ::types_error::{PgError, PgResult, ERRCODE_CARDINALITY_VIOLATION};
use ::types_fmgr::{FmgrInfo, LocalFcinfo};
use ::types_nodes::bitmapset::Bitmapset;
use ::types_nodes::list::NodeList;
use ::types_nodes::node_tree::Node;
use ::types_nodes::primnodes::{SubLinkType, SubPlan, TargetEntry};
use ::types_nodes::NodeTag;
use ::types_scan::sdir::ScanDirection;
use ::types_slot::{SlotData, TupleSlotKind};
use ::types_tuple::TupleDescData;
use Datum_crate::Datum;

use crate::procnode::{exec_proc_node, with_eval_slots_outer, PlanStateNode};

pub(crate) struct SubPlanState<'mcx> {
    sub_link_type: SubLinkType,
    first_col_type: ::types_core::Oid,
    set_param: PgVec<'mcx, i32>,
    plan_id: i32,
    ps_cell: core::ptr::NonNull<Option<PlanStateNode<'mcx>>>,
    cur_ecxt: EcxtId,
}

fn check_subplan_initialized(cell: NonNull<()>, subplan: &SubPlan<'_>) -> PgResult<()> {
    // SAFETY: es_subplanstates cells are arena-live Option<PlanStateNode> installed by InitPlan.
    if unsafe { (*cell.cast::<Option<PlanStateNode<'_>>>().as_ptr()).is_none() } {
        return Err(Box::new(PgError::error(format!(
            "subplan \"{}\" was not initialized",
            subplan.plan_name.unwrap_or("?")
        ))));
    }
    Ok(())
}

/// `ExecInitSubPlan`: an InitPlan waits on its setParams, whose first read runs it.
pub(crate) fn exec_init_sub_plan<'mcx>(
    subplan: &SubPlan<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    let mcx = estate.es_query_cxt;
    if subplan.subLinkType == SubLinkType::CTE_SUBLINK {
        debug_assert!(
            subplan.parParam.is_nil() && !subplan.useHashTable && subplan.testexpr.is_none()
        );
        return Ok(());
    }
    if !subplan.parParam.is_nil() || subplan.useHashTable || subplan.testexpr.is_some() {
        panic!(
            "ExecInitSubPlan (nodeSubplan.c): correlated/hashed/testexpr SubPlan \
             \"{}\" — only uncorrelated initplans are ported",
            subplan.plan_name.unwrap_or("?")
        );
    }
    if !matches!(
        subplan.subLinkType,
        SubLinkType::EXISTS_SUBLINK
            | SubLinkType::EXPR_SUBLINK
            | SubLinkType::ARRAY_SUBLINK
            | SubLinkType::ROWCOMPARE_SUBLINK
            | SubLinkType::MULTIEXPR_SUBLINK
    ) {
        panic!(
            "ExecInitSubPlan (nodeSubplan.c): {:?} initplan not ported",
            subplan.subLinkType
        );
    }
    let cell = estate
        .es_subplanstates
        .get((subplan.plan_id - 1) as usize)
        .unwrap_or_else(|| {
            types_error::elog_error!(
                "subplan \"{}\" was not initialized",
                subplan.plan_name.unwrap_or("?")
            )
        })
        .0;
    check_subplan_initialized(cell, subplan)?;

    let mut set_param: PgVec<'mcx, i32> = PgVec::new_in(mcx);
    for id in subplan.setParam.iter() {
        set_param.push(id);
    }
    debug_assert!(
        set_param.len() == 1
            || matches!(
                subplan.subLinkType,
                SubLinkType::ROWCOMPARE_SUBLINK | SubLinkType::MULTIEXPR_SUBLINK
            )
    );

    let cur_ecxt = estate.exec_assign_expr_context();
    let mut boxed = ::mcx::alloc_in(
        mcx,
        SubPlanState {
            sub_link_type: subplan.subLinkType,
            first_col_type: subplan.firstColType,
            set_param,
            plan_id: subplan.plan_id,
            ps_cell: cell.cast(),
            cur_ecxt,
        },
    )?;
    let raw: *mut SubPlanState<'mcx> = &mut *boxed;
    core::mem::forget(boxed);
    // SAFETY: raw comes from a live arena allocation.
    let erased = SubplanStateCell(unsafe { core::ptr::NonNull::new_unchecked(raw) }.cast());
    // SAFETY: same allocation, shared read after the forget.
    let sstate: &SubPlanState<'mcx> = unsafe { &*raw };

    for id in sstate.set_param.iter() {
        let pid = *id as usize;
        estate.es_param_exec_vals[pid].exec_plan = true;
        estate.es_param_subplans[pid] = Some(erased);
    }
    Ok(())
}

/// The [`executils::CteProcHook`] impl: the next row of a CTE's subplan. The cell is empty meanwhile.
///
/// # Safety
/// `cell` is an es_subplanstates entry installed by InitPlan on this estate.
pub(crate) unsafe fn cte_proc_hook<'mcx>(
    cell: ::executils::SubplanStateCell,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<::executils::ExecSlotId>> {
    // SAFETY: caller contract; 'mcx is the estate's own.
    let slot = unsafe { &mut *cell.0.cast::<Option<PlanStateNode<'mcx>>>().as_ptr() };
    let mut ps = slot
        .take()
        .unwrap_or_else(|| panic!("recursive CTE plan execution (nodeCtescan.c)"));
    let result = exec_proc_node(&mut ps, estate);
    *slot = Some(ps);
    result
}

/// The [`executils::SubplanHook`] impl.
///
/// # Safety
/// `p` is an es_query_cxt-lifetime SubPlanState installed by
/// [`exec_init_sub_plan`] on the same estate.
pub(crate) unsafe fn subplan_hook(
    p: core::ptr::NonNull<()>,
    estate: &mut EStateData<'_>,
) -> PgResult<()> {
    // SAFETY: caller contract; 'mcx is the estate's own.
    let sstate = unsafe { &*p.cast::<SubPlanState<'_>>().as_ptr() };
    exec_set_param_plan(sstate, estate)
}

#[track_caller]
#[cold]
#[inline(never)]
fn too_many_rows(funcname: &'static str) -> Box<PgError> {
    Box::new(
        PgError::error(
            "more than one row returned by a subquery used as an expression".to_string(),
        )
        .with_sqlstate(ERRCODE_CARDINALITY_VIOLATION)
        .with_funcname(funcname),
    )
}

pub(crate) fn datum_copy_in<'mcx>(
    mcx: Mcx<'mcx>,
    value: Datum_crate::Datum,
    attlen: i16,
) -> PgResult<Datum_crate::Datum> {
    let p = value.as_usize() as *const u8;
    if p.is_null() {
        return Ok(Datum::null());
    }
    let size = datum_image_size(value, attlen);
    // SAFETY: `size` bytes readable per datum_image_size's arms.
    let src = unsafe { core::slice::from_raw_parts(p, size) };
    let out = ::mcx::slice_in(mcx, src)?;
    Ok(Datum::from_usize(out.leak().as_ptr() as usize))
}

/// `UpdateChangedParamSet` over the estate's SubPlans.
pub(crate) fn mark_hashed_subplans_stale<'mcx>(
    estate: &mut EStateData<'mcx>,
    chg: &::types_nodes::bitmapset::Bitmapset<'mcx>,
) -> PgResult<()> {
    if estate.es_subplan_param_indexed != estate.es_subplan_expr_states.len() {
        rebuild_subplan_param_index(estate);
    }
    let mcx = estate.es_query_cxt;
    let mut x = chg.next_member(-1);
    while x >= 0 {
        let key = (x as u64) << 32;
        let mut k = estate.es_subplan_param_index.partition_point(|&e| e < key);
        while let Some(&e) = estate.es_subplan_param_index.get(k) {
            if e >> 32 != x as u64 {
                break;
            }
            k += 1;
            let (p, _) = estate.es_subplan_expr_states[(e & 0xffff_ffff) as usize];
            // SAFETY: entries are SubPlanExprStates leaked on this estate.
            let sstate = unsafe { &mut *p.cast::<SubPlanExprState<'mcx>>().as_ptr() };
            // A rescan inside this SubPlan's own tree never makes its own hash table stale.
            // SAFETY: the cell lives as long as the query.
            if unsafe { (*sstate.ps_cell.as_ptr()).is_none() } {
                continue;
            }
            sstate.chg_param.add_member(mcx, x)?;
            if let Some(h) = sstate.hashed.as_mut() {
                h.built = false;
            }
        }
        x = chg.next_member(x);
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn rebuild_subplan_param_index(estate: &mut EStateData<'_>) {
    let index = &mut estate.es_subplan_param_index;
    index.clear();
    for (i, &(p, _)) in estate.es_subplan_expr_states.iter().enumerate() {
        // SAFETY: entries are SubPlanExprStates leaked on this estate.
        let sstate = unsafe { &*p.cast::<SubPlanExprState<'_>>().as_ptr() };
        let all_param = &sstate.plan.as_plan().expect("plan node").allParam;
        let mut x = all_param.next_member(-1);
        while x >= 0 {
            index.push(((x as u64) << 32) | i as u64);
            x = all_param.next_member(x);
        }
    }
    index.sort_unstable();
    estate.es_subplan_param_indexed = estate.es_subplan_expr_states.len();
}

pub(crate) struct SubPlanExprState<'mcx> {
    sub_link_type: SubLinkType,
    first_col_type: ::types_core::Oid,
    par_param: PgVec<'mcx, i32>,
    param_ids: PgVec<'mcx, i32>,
    set_param: PgVec<'mcx, i32>,
    /// Params changed since, for the next evaluation's rescan.
    chg_param: ::types_nodes::bitmapset::Bitmapset<'mcx>,
    plan: Node<'mcx>,
    ps_cell: NonNull<Option<PlanStateNode<'mcx>>>,
    testexpr: Option<PgBox<'mcx, ExprState<'mcx>>>,
    cur_buf: PgVec<'mcx, u8>,
    array_ctx: Option<::mcx::MemoryContext>,
    hashed: Option<HashedSubPlanState<'mcx>>,
}

pub(crate) struct HashedSubPlanState<'mcx> {
    unknown_eq_false: bool,
    built: bool,
    havehashrows: bool,
    havenullrows: bool,
    hashtable: Option<::execgrouping::TupleHashTable<'mcx>>,
    hashnulls: Option<::execgrouping::TupleHashTable<'mcx>>,
    table_ctx: ::mcx::MemoryContext,
    hashtempcxt: ::mcx::MemoryContext,
    key_col_idx: PgVec<'mcx, i16>,
    tab_eq_funcoids: PgVec<'mcx, ::types_core::Oid>,
    tab_hash_funcs: PgVec<'mcx, ::types_core::Oid>,
    tab_collations: PgVec<'mcx, ::types_core::Oid>,
    cur_eq_funcs: PgVec<'mcx, FmgrInfo>,
    lhs_hash_funcs: PgVec<'mcx, FmgrInfo>,
    cross_type: bool,
    proj_left: PgBox<'mcx, ExprState<'mcx>>,
    proj_right: PgBox<'mcx, ExprState<'mcx>>,
    lhs_slot: ExecSlotId,
    rhs_slot: ExecSlotId,
    desc_right: Rc<TupleDescData<'mcx>>,
    probe_slot: SlotData<'mcx>,
}

/// The [`executils::SubplanEvalHook`]: `ExecSubPlan`.
///
/// # Safety
/// `p` is a SubPlanExprState installed by [`subplan_expr_init_hook`] on the
/// same estate; `ecxt` holds the row's slots; `outer` is read in place of its outer row.
pub(crate) unsafe fn subplan_expr_eval_hook<'mcx>(
    p: NonNull<()>,
    estate: &mut EStateData<'mcx>,
    ecxt: EcxtId,
    outer: Option<&mut SlotData<'mcx>>,
) -> PgResult<NullableDatum> {
    stack_depth_core::check_stack_depth()?;
    crate::cfi()?;
    // SAFETY: caller contract; 'mcx is the estate's own.
    let sstate = unsafe { &mut *p.cast::<SubPlanExprState<'_>>().as_ptr() };
    let saved_dir = estate.es_direction;
    estate.es_direction = ScanDirection::ForwardScanDirection;
    let result = if sstate.hashed.is_some() {
        exec_hash_sub_plan(sstate, estate, ecxt, outer)
    } else {
        exec_scan_sub_plan(sstate, estate, ecxt, outer)
    };
    estate.es_direction = saved_dir;
    result
}
