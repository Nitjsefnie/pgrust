// EvalPlanQual (execMain.c).

use crate::procnode::{exec_end_node, exec_init_node, exec_proc_node, PlanStateNode};
use ::executils::{EStateData, EpqSubs, ExecSlotId};
use ::types_error::PgResult;
use ::types_nodes::{Node, NodeTag};

pub struct EpqState<'mcx> {
    pub plan: Option<Node<'mcx>>,
    pub recheck: Option<PlanStateNode<'mcx>>,
    pub result_rti: u32,
    /// C `EPQState.epqParam` (EvalPlanQualInit): the PARAM_EXEC slot the planner forced onto every
    /// scan node below the owner (finalize_plan's scan_params, subselect.c), so a recheck rescan
    /// can be driven through chgParam.
    pub epq_param: i32,
    /// C `recheckestate->es_subplanstates` (EvalPlanQualStart, execMain.c:3119): the recheck's
    /// subplan cells, swapped into the parent estate for the recheck's span.
    pub subplanstates: ::mcx::PgVec<'mcx, ::executils::SubplanStateCell>,
    pub subplan_chg: ::mcx::PgVec<'mcx, ::types_nodes::bitmapset::Bitmapset<'mcx>>,
    /// What evaluates each InitPlan parameter in the recheck (`execPlan` of its `es_param_exec_vals`).
    pub param_subplans: ::mcx::PgVec<'mcx, Option<::executils::SubplanStateCell>>,
    /// The parameters as the last recheck left them: what its own InitPlans, which run once, returned.
    pub param_vals: ::mcx::PgVec<'mcx, ::types_portal::params::ParamExecData>,
    /// The fresh cells above, ended by `eval_plan_qual_end`.
    pub fresh_subplanstates: ::mcx::PgVec<'mcx, ::executils::SubplanStateCell>,
}

/// `EvalPlanQual`: `Some` = new candidate tuple, `None` = skip the row.
pub fn eval_plan_qual<'mcx>(
    epq: &mut EpqState<'mcx>,
    subs: &mut Option<EpqSubs<'mcx>>,
    estate: &mut EStateData<'mcx>,
    inputslot: ExecSlotId,
) -> PgResult<Option<ExecSlotId>> {
    ::executils::ensure_epq_subs(
        subs,
        estate.es_query_cxt,
        estate.epq_rtsize(),
        epq.result_rti,
    );
    // ExecSetParamPlanMulti(planTree->extParam): the parent's InitPlans run in the parent, with the rescan they wait for
    let plan = epq.plan.expect("EPQ owner has a subplan");
    let outside = &plan.as_plan().expect("plan-tree node").extParam;
    let mut pid = outside.next_member(-1);
    while pid >= 0 {
        ::executils::exec_eval_param_exec_params(estate, &[pid as u32])?;
        pid = outside.next_member(pid);
    }
    let mut params = ::mcx::PgVec::new_in(estate.es_query_cxt);
    ::mcx::pgvec_reserve(&mut params, estate.es_param_exec_vals.len())?;
    params.extend_from_slice(&estate.es_param_exec_vals);
    if epq.recheck.is_none() {
        init_recheck_subplans(epq, estate)?;
    }
    let saved_subs = core::mem::replace(&mut estate.es_epq, subs.take());
    let saved_active = estate.es_epq_active;
    let saved_param = estate.es_epq_param;
    estate.es_epq_active = true;
    estate.es_epq_param = epq.epq_param;
    swap_subplans(epq, estate);
    let r = eval_plan_qual_begin(epq, estate, &params)
        .and_then(|()| eval_plan_qual_guts(epq, estate, inputslot));
    swap_subplans(epq, estate);
    epq.param_vals.clear();
    ::mcx::pgvec_reserve(&mut epq.param_vals, params.len())?;
    epq.param_vals.extend_from_slice(&estate.es_param_exec_vals);
    estate.es_param_exec_vals.copy_from_slice(&params);
    estate.es_epq_active = saved_active;
    estate.es_epq_param = saved_param;
    *subs = core::mem::replace(&mut estate.es_epq, saved_subs);
    r
}

/// The recheck's subplans in the estate for the parent's, or back.
fn swap_subplans<'mcx>(epq: &mut EpqState<'mcx>, estate: &mut EStateData<'mcx>) {
    core::mem::swap(&mut epq.subplanstates, &mut estate.es_subplanstates);
    core::mem::swap(&mut epq.subplan_chg, &mut estate.es_subplan_chg);
    core::mem::swap(&mut epq.param_subplans, &mut estate.es_param_subplans);
    // a WITH query both read has one state, and one rescan it waits for
    for (i, cell) in epq.subplanstates.iter().enumerate() {
        if estate
            .es_subplanstates
            .get(i)
            .is_some_and(|c| c.0 == cell.0)
        {
            core::mem::swap(&mut epq.subplan_chg[i], &mut estate.es_subplan_chg[i]);
        }
    }
}

fn eval_plan_qual_guts<'mcx>(
    epq: &mut EpqState<'mcx>,
    estate: &mut EStateData<'mcx>,
    inputslot: ExecSlotId,
) -> PgResult<Option<ExecSlotId>> {
    let mcx = estate.es_query_cxt;
    let idx = (epq.result_rti - 1) as usize;
    let testslot = eval_plan_qual_slot(epq, estate)?;
    if testslot != inputslot {
        let (dst, src) = slot_pair_mut(estate, testslot, inputslot);
        exectuples::exec_copy_slot(dst, src, mcx, mcx)?;
    }

    {
        let subs = estate.es_epq.as_mut().expect("EPQ state installed");
        subs.relsubs_done[idx] = false;
        subs.relsubs_blocked[idx] = false;
    }

    let slot = eval_plan_qual_next(epq, estate)?;

    if let Some(s) = slot {
        // A projection-less recheck would hand back the test slot, which the
        // clear below destroys (real subplans project: junk ctid).
        assert_ne!(
            s, testslot,
            "EvalPlanQual (execMain.c): recheck returned the test slot"
        );
        exectuples::exec_materialize_slot(estate.slot_mut(s), mcx)?;
    }

    exectuples::exec_clear_tuple(estate.slot_mut(testslot), mcx);
    estate
        .es_epq
        .as_mut()
        .expect("EPQ state installed")
        .relsubs_blocked[idx] = true;

    Ok(slot)
}

/// `EvalPlanQualSlot` (execMain.c): the rel's per-rti test slot, made on first use.
pub(crate) fn eval_plan_qual_slot<'mcx>(
    epq: &mut EpqState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<ExecSlotId> {
    let mcx = estate.es_query_cxt;
    let idx = (epq.result_rti - 1) as usize;
    if estate
        .es_epq
        .as_ref()
        .expect("EPQ state installed")
        .relsubs_slot[idx]
        .is_none()
    {
        let (kind, desc) = {
            let rel = estate.es_relations[idx]
                .as_ref()
                .expect("EPQ relation opened");
            (tableam::table_slot_callbacks(rel), rel.rd_att.clone())
        };
        let slot = exectuples::make_tuple_table_slot(mcx, kind, Some(desc));
        let id = ExecSlotId(estate.es_tupleTable.len() as u32);
        estate.es_tupleTable.push(slot);
        estate
            .es_epq
            .as_mut()
            .expect("EPQ state installed")
            .relsubs_slot[idx] = Some(id);
    }
    Ok(estate
        .es_epq
        .as_ref()
        .expect("EPQ state installed")
        .relsubs_slot[idx]
        .expect("just ensured"))
}

/// `EvalPlanQualNext` (execMain.c): one pull of the recheck tree.
pub(crate) fn eval_plan_qual_next<'mcx>(
    epq: &mut EpqState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    exec_proc_node(epq.recheck.as_mut().expect("begun"), estate)
}

/// `EvalPlanQualBegin` (execMain.c): reset+rescan an already-built recheck
/// tree (relsubs_done reloaded from relsubs_blocked, so result rels with no
/// parked tuple stay blocked), or fall to the first-run Start arm.
pub(crate) fn eval_plan_qual_begin<'mcx>(
    epq: &mut EpqState<'mcx>,
    estate: &mut EStateData<'mcx>,
    params: &[::types_portal::params::ParamExecData],
) -> PgResult<()> {
    if let Some(recheck) = epq.recheck.as_mut() {
        let subs = estate.es_epq.as_mut().expect("EPQ state installed");
        for i in 0..subs.relsubs_done.len() {
            subs.relsubs_done[i] = subs.relsubs_blocked[i];
        }
        // An InitPlan the parent has not asked for is the recheck's own: it keeps its value until its parameters change.
        for (now, last) in estate.es_param_exec_vals.iter_mut().zip(&epq.param_vals) {
            if now.exec_plan {
                *now = *last;
            }
        }
        if epq.epq_param >= 0 {
            let mcx = estate.es_query_cxt;
            let chg = ::types_nodes::bitmapset::Bitmapset::make_singleton(mcx, epq.epq_param)?;
            let plan = epq.plan.expect("EPQ owner has a subplan");
            return crate::execami::exec_re_scan_chg_forced(recheck, plan, estate, &chg);
        }
        return crate::execami::exec_re_scan(recheck, estate);
    }
    let r = eval_plan_qual_start(epq, estate);
    // the InitPlans the new states came with are evaluated already, or by the parent's own
    estate.es_param_exec_vals.copy_from_slice(params);
    r
}

/// `EvalPlanQualStart` (execMain.c).
pub(crate) fn eval_plan_qual_start<'mcx>(
    epq: &mut EpqState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    let plan = epq.plan.expect("ModifyTable has a subplan");
    check_epq_plan(plan);
    debug_assert!(
        estate.es_epq.is_some(),
        "EvalPlanQualSlot precedes EvalPlanQual"
    );
    let saved_instrument = core::mem::replace(&mut estate.es_instrument, 0);
    let inited = exec_init_node(Some(plan), estate, 0);
    estate.es_instrument = saved_instrument;
    epq.recheck = Some(inited?.expect("recheck subplan"));
    let subs = estate.es_epq.as_mut().expect("EPQ state installed");
    for i in 0..subs.relsubs_done.len() {
        subs.relsubs_done[i] = subs.relsubs_blocked[i];
    }
    Ok(())
}

fn init_recheck_subplans<'mcx>(
    epq: &mut EpqState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    let mcx = estate.es_query_cxt;
    epq.subplanstates = ::mcx::PgVec::new_in(mcx);
    epq.subplan_chg = ::mcx::PgVec::new_in(mcx);
    epq.fresh_subplanstates = ::mcx::PgVec::new_in(mcx);
    epq.param_subplans = ::mcx::PgVec::new_in(mcx);
    epq.param_vals = ::mcx::PgVec::new_in(mcx);
    ::mcx::pgvec_reserve(&mut epq.param_subplans, estate.es_param_subplans.len())?;
    epq.param_subplans
        .extend_from_slice(&estate.es_param_subplans);
    let saved_instrument = core::mem::replace(&mut estate.es_instrument, 0);
    let r = init_recheck_subplans_guts(epq, estate);
    estate.es_instrument = saved_instrument;
    r
}

fn init_recheck_subplans_guts<'mcx>(
    epq: &mut EpqState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    let mcx = estate.es_query_cxt;
    let pstmt = estate
        .es_plannedstmt
        .expect("EvalPlanQualStart under a planned statement");
    for (i, subplan) in pstmt.subplans.iter().enumerate() {
        let Some(&parent) = estate.es_subplanstates.get(i) else {
            break;
        };
        let fresh = subplan.filter(|sp| {
            !matches!(
                sp.node_tag(),
                NodeTag::T_RecursiveUnion | NodeTag::T_ModifyTable
            )
        });
        let cell = match fresh {
            Some(subplan) => {
                // a subplan's own subplans are the recheck's too
                swap_subplans(epq, estate);
                let ps = exec_init_node(Some(subplan), estate, 0);
                swap_subplans(epq, estate);
                let ps = ps?.expect("subplans cells are plan trees");
                let mut cell = ::mcx::alloc_in(mcx, Some(ps))?;
                let raw: *mut Option<PlanStateNode<'_>> = &mut *cell;
                core::mem::forget(cell);
                // SAFETY: raw comes from a live arena allocation.
                let cell = ::executils::SubplanStateCell(
                    unsafe { core::ptr::NonNull::new_unchecked(raw) }.cast(),
                );
                // The parent's list carries it too, so ExecutorEnd's walk and
                // the abort-path drop reach it (C frees it with the child estate).
                estate.es_subplanstates.push(cell);
                estate
                    .es_subplan_chg
                    .push(::types_nodes::bitmapset::Bitmapset::empty());
                epq.fresh_subplanstates.push(cell);
                cell
            }
            None => parent,
        };
        epq.subplanstates.push(cell);
        epq.subplan_chg
            .push(::types_nodes::bitmapset::Bitmapset::empty());
    }
    Ok(())
}

// The recheck tree re-runs against the parent estate.
pub(crate) fn check_epq_plan(plan: Node<'_>) {
    let ok = matches!(
        plan.node_tag(),
        NodeTag::T_Append
            | NodeTag::T_MergeAppend
            | NodeTag::T_SeqScan
            | NodeTag::T_SampleScan
            | NodeTag::T_ForeignScan
            | NodeTag::T_ProjectSet
            | NodeTag::T_TableFuncScan
            | NodeTag::T_NamedTuplestoreScan
            | NodeTag::T_TidScan
            | NodeTag::T_TidRangeScan
            | NodeTag::T_IndexScan
            | NodeTag::T_IndexOnlyScan
            | NodeTag::T_BitmapHeapScan
            | NodeTag::T_BitmapIndexScan
            | NodeTag::T_BitmapAnd
            | NodeTag::T_BitmapOr
            | NodeTag::T_NestLoop
            | NodeTag::T_MergeJoin
            | NodeTag::T_HashJoin
            | NodeTag::T_Hash
            | NodeTag::T_Sort
            | NodeTag::T_IncrementalSort
            | NodeTag::T_Material
            | NodeTag::T_Memoize
            | NodeTag::T_Result
            | NodeTag::T_ValuesScan
            | NodeTag::T_CteScan
            | NodeTag::T_SubqueryScan
            | NodeTag::T_FunctionScan
            | NodeTag::T_LockRows
            | NodeTag::T_Limit
            | NodeTag::T_Unique
            | NodeTag::T_Agg
            | NodeTag::T_Group
            | NodeTag::T_WindowAgg
            | NodeTag::T_SetOp
    );
    if !ok {
        panic!(
            "EvalPlanQualStart (execMain.c): {:?} recheck plan \
             (subquery/aggregate EPQ) not exercised",
            plan.node_tag()
        );
    }
    if let Some(scanrelid) = table_scan_scanrelid(plan) {
        if scanrelid == 0 && plan.as_foreign_scan().is_none() {
            panic!(
                "ExecScanReScan (execScan.c): unexpected scan node {:?} with \
                 scanrelid == 0 in a recheck plan",
                plan.node_tag()
            );
        }
    }
    if let Some(ap) = plan.as_append() {
        for child in ap.appendplans.iter() {
            check_epq_plan(child);
        }
    }
    if let Some(ma) = plan.as_merge_append() {
        for child in ma.mergeplans.iter() {
            check_epq_plan(child);
        }
    }
    // BitmapAnd/BitmapOr carry their inputs in bitmapplans, not lefttree
    // (nodeBitmapAnd.c/nodeBitmapOr.c).
    if let Some(ba) = plan.as_bitmap_and() {
        for child in ba.bitmapplans.iter() {
            check_epq_plan(child);
        }
    }
    if let Some(bo) = plan.as_bitmap_or() {
        for child in bo.bitmapplans.iter() {
            check_epq_plan(child);
        }
    }
    if let Some(sq) = plan.as_subquery_scan() {
        if let Some(sub) = sq.subplan {
            check_epq_plan(sub);
        }
    }
    if let Some(p) = plan.as_plan() {
        if let Some(l) = p.lefttree {
            check_epq_plan(l);
        }
        if let Some(r) = p.righttree {
            check_epq_plan(r);
        }
    }
}

/// `scanrelid` of the ADMITTED table-scan tags (the shapes whose EPQ fetch goes through
/// ExecScanFetch's rti-indexed relsubs arrays.
fn table_scan_scanrelid(plan: Node<'_>) -> Option<u32> {
    if let Some(s) = plan.as_seq_scan() {
        return Some(s.scan.scanrelid);
    }
    if let Some(s) = plan.as_tid_scan() {
        return Some(s.scan.scanrelid);
    }
    if let Some(s) = plan.as_tid_range_scan() {
        return Some(s.scan.scanrelid);
    }
    if let Some(s) = plan.as_index_scan() {
        return Some(s.scan.scanrelid);
    }
    if let Some(s) = plan.as_index_only_scan() {
        return Some(s.scan.scanrelid);
    }
    if let Some(s) = plan.as_bitmap_heap_scan() {
        return Some(s.scan.scanrelid);
    }
    if let Some(s) = plan.as_sample_scan() {
        return Some(s.scan.scanrelid);
    }
    if let Some(s) = plan.as_foreign_scan() {
        return Some(s.scan.scanrelid);
    }
    None
}

fn slot_pair_mut<'a, 'mcx>(
    estate: &'a mut EStateData<'mcx>,
    a: ExecSlotId,
    b: ExecSlotId,
) -> (
    &'a mut types_slot::SlotData<'mcx>,
    &'a mut types_slot::SlotData<'mcx>,
) {
    let (i, j) = (a.0 as usize, b.0 as usize);
    debug_assert_ne!(i, j);
    let slots = &mut estate.es_tupleTable[..];
    if i < j {
        let (lo, hi) = slots.split_at_mut(j);
        (&mut lo[i], &mut hi[0])
    } else {
        let (lo, hi) = slots.split_at_mut(i);
        (&mut hi[0], &mut lo[j])
    }
}

/// `EvalPlanQualEnd`, at `ExecEndModifyTable`/`ExecEndLockRows`.
pub fn eval_plan_qual_end<'mcx>(
    epq: &mut EpqState<'mcx>,
    subs: &mut Option<EpqSubs<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    if let Some(mut recheck) = epq.recheck.take() {
        exec_end_node(&mut recheck, estate)?;
    }
    let mcx = estate.es_query_cxt;
    let cells = core::mem::replace(&mut epq.fresh_subplanstates, ::mcx::PgVec::new_in(mcx));
    epq.subplanstates = ::mcx::PgVec::new_in(mcx);
    epq.subplan_chg = ::mcx::PgVec::new_in(mcx);
    epq.param_subplans = ::mcx::PgVec::new_in(mcx);
    epq.param_vals = ::mcx::PgVec::new_in(mcx);
    for i in 0..cells.len() {
        // SAFETY: init_recheck_subplans created this arena cell.
        let slot = unsafe { &mut *cells[i].0.cast::<Option<PlanStateNode<'mcx>>>().as_ptr() };
        if let Some(mut ps) = slot.take() {
            exec_end_node(&mut ps, estate)?;
        }
    }
    let n = subs.as_ref().map_or(0, |s| s.relsubs_slot.len());
    for i in 0..n {
        if let Some(id) = subs.as_ref().expect("checked").relsubs_slot[i] {
            exectuples::exec_clear_tuple(estate.slot_mut(id), mcx);
        }
    }
    Ok(())
}

::mcx::forget_safe_struct!(EpqState<'_> {
    plan,
    recheck,
    result_rti,
    epq_param,
    subplanstates,
    subplan_chg,
    param_subplans,
    fresh_subplanstates;
    // plain values, nothing to drop
    param_vals
});
