// nodeIncrementalSort.c: two-mode sort over prefix-sorted input.
#![allow(non_snake_case)]

use core::ptr::NonNull;
use std::rc::Rc;

use ::executils::{EStateData, EcxtId, ExecSlotId, RetainedTupleCtx};
use ::mcx::{Mcx, MemoryContext, PgVec};
use ::tuplesort::{Tuplesort, TUPLESORT_ALLOWBOUNDED, TUPLESORT_NONE};
use ::types_core::instrument::IncrementalSortInfo;
use ::types_core::Oid;
use ::types_error::{PgError, PgResult};
use ::types_fmgr::FmgrInfo;
use ::types_nodes::plannodes::IncrementalSort;
use ::types_scan::sdir::{ForwardScanDirection, ScanDirectionIsForward};
use ::types_slot::{SlotData, TupleSlotKind, EXEC_FLAG_BACKWARD, EXEC_FLAG_MARK};
use ::types_tuple::TupleDescData;

pub fn init_seams() {}

mod groups;
use groups::*;
#[cfg(test)]
mod tests;

const DEFAULT_MIN_GROUP_SIZE: i64 = 32;
const DEFAULT_MAX_FULL_SORT_GROUP_SIZE: i64 = 2 * DEFAULT_MIN_GROUP_SIZE;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExecStatus {
    LoadFullsort,
    LoadPrefixsort,
    ReadFullsort,
    ReadPrefixsort,
}

pub struct IncrementalSortState<'mcx> {
    pub plan: &'mcx IncrementalSort<'mcx>,
    pub ps_ExprContext: EcxtId,
    pub ps_ResultTupleDesc: Option<Rc<TupleDescData<'static>>>,
    pub ps_ResultTupleSlot: ExecSlotId,
    pub bounded: bool,
    pub bound: i64,
    /// `bounded` when the sorts below were made.
    sorts_bounded: bool,
    outer_desc: Option<Rc<TupleDescData<'static>>>,
    execution_status: ExecStatus,
    outer_node_done: bool,
    bound_done: i64,
    n_fullsort_remaining: i64,
    fullsort_state: Option<Tuplesort>,
    prefixsort_state: Option<Tuplesort>,
    group_pivot: SlotData<'mcx>,
    // group_pivot's image lives here, one group boundary at a time (C: the slot's tts_mcxt, pfreed
    // by the next ExecCopySlot.
    pivot_ctx: RetainedTupleCtx,
    transfer_tuple: SlotData<'mcx>,
    presorted: Option<PresortedKeys<'mcx>>,
}

// C PresortedKeyData: the pre-cached equality function of one presorted key.
struct PresortedKeyData {
    attno: i16,
    flinfo: FmgrInfo,
    collation: Oid,
}

struct PresortedKeys<'mcx> {
    keys: PgVec<'mcx, PresortedKeyData>,
    // The per-tuple context of ps_ExprContext: the result mcx of every equality call (C:
    // CurrentMemoryContext).
    per_tuple: NonNull<MemoryContext>,
}

/// `ExecInitIncrementalSort` minus child linkage: the caller (execProcnode's
/// arm) inits the outer child with unmodified eflags and passes its result
/// type.
pub fn exec_init_incremental_sort<'mcx>(
    node: &'mcx IncrementalSort<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
    outer_desc: &Rc<TupleDescData<'static>>,
    result_desc: Rc<TupleDescData<'static>>,
) -> PgResult<IncrementalSortState<'mcx>> {
    debug_assert!(eflags & (EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK) == 0);
    let mcx = estate.es_query_cxt;
    let ps_ExprContext = estate.exec_assign_expr_context();
    let ps_ResultTupleSlot =
        estate.exec_init_extra_tuple_slot(Some(result_desc.clone()), TupleSlotKind::MinimalTuple);
    let group_pivot = exectuples::make_tuple_table_slot(
        mcx,
        TupleSlotKind::MinimalTuple,
        Some(outer_desc.clone()),
    );
    let pivot_ctx = RetainedTupleCtx::new(mcx, "IncrementalSort group pivot")?;
    let transfer_tuple = exectuples::make_tuple_table_slot(
        mcx,
        TupleSlotKind::MinimalTuple,
        Some(outer_desc.clone()),
    );
    Ok(IncrementalSortState {
        plan: node,
        ps_ExprContext,
        ps_ResultTupleDesc: Some(result_desc),
        ps_ResultTupleSlot,
        bounded: false,
        bound: 0,
        sorts_bounded: false,
        outer_desc: Some(outer_desc.clone()),
        execution_status: ExecStatus::LoadFullsort,
        outer_node_done: false,
        bound_done: 0,
        n_fullsort_remaining: 0,
        fullsort_state: None,
        prefixsort_state: None,
        group_pivot,
        pivot_ctx,
        transfer_tuple,
        presorted: None,
    })
}

/// `ExecIncrementalSort`.
pub fn exec_incremental_sort<'mcx, F>(
    node: &mut IncrementalSortState<'mcx>,
    estate: &mut EStateData<'mcx>,
    mut fetch_outer: F,
) -> PgResult<Option<ExecSlotId>>
where
    F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
{
    if init_small::globals::InterruptPending() {
        postgres_seams::check_for_interrupts::call()?;
    }
    let mcx = estate.es_query_cxt;
    let dir = estate.es_direction;
    let forward = ScanDirectionIsForward(dir);
    let plan = node.plan;
    let mut n_tuples: i64 = 0;

    if matches!(
        node.execution_status,
        ExecStatus::ReadFullsort | ExecStatus::ReadPrefixsort
    ) {
        let ts = if node.execution_status == ExecStatus::ReadFullsort {
            node.fullsort_state.as_mut().unwrap()
        } else {
            node.prefixsort_state.as_mut().unwrap()
        };
        let slot = estate.slot_mut(node.ps_ResultTupleSlot);
        if ts.gettupleslot(forward, false, slot, mcx)? {
            return Ok(Some(node.ps_ResultTupleSlot));
        }
        if node.outer_node_done {
            return Ok(None);
        }
        if node.n_fullsort_remaining > 0 {
            // Another prefix key group is still parked in the full sort state.
            switch_to_presorted_prefix_mode(node, estate)?;
        } else {
            node.execution_status = ExecStatus::LoadFullsort;
        }
    }

    estate.es_direction = ForwardScanDirection;

    if node.execution_status == ExecStatus::LoadFullsort {
        match &mut node.fullsort_state {
            None => {
                // The prefix eq detoasts compressed by-ref keys through the
                // per-tuple result mcx; every compare site resets
                // ps_ExprContext afterwards (C: econtext per-tuple memory).
                // SAFETY: the ps_ExprContext outlives the node (same estate).
                unsafe {
                    prepare_presorted_cols(
                        node,
                        mcx,
                        estate.ecxt(node.ps_ExprContext).per_tuple_mcx(),
                    )?
                };
                node.sorts_bounded = node.bounded;
                node.fullsort_state = Some(Tuplesort::begin_heap(
                    node.outer_desc
                        .clone()
                        .expect("incremental sort already ended"),
                    plan.sort.sortColIdx,
                    plan.sort.sortOperators,
                    plan.sort.collations,
                    plan.sort.nullsFirst,
                    init_small::globals::work_mem(),
                    fullsort_opts(node.bounded),
                )?);
            }
            Some(ts) => ts.reset()?,
        }

        let min_group_size = if node.bounded {
            let current_bound = node.bound - node.bound_done;
            // Full-sort batches stay small; top-n only pays below the minimum
            // group size.
            if current_bound < DEFAULT_MIN_GROUP_SIZE {
                node.fullsort_state
                    .as_mut()
                    .unwrap()
                    .set_bound(current_bound);
            }
            DEFAULT_MIN_GROUP_SIZE.min(current_bound)
        } else {
            DEFAULT_MIN_GROUP_SIZE
        };

        if !node.group_pivot.base().is_empty() {
            node.fullsort_state
                .as_mut()
                .unwrap()
                .puttupleslot(&mut node.group_pivot, mcx)?;
            n_tuples += 1;
            if n_tuples != min_group_size {
                node.pivot_ctx.clear_slot(&mut node.group_pivot);
            }
        }

        loop {
            let fetched = fetch_outer(estate)?;
            let Some(outer_id) = fetched else {
                node.outer_node_done = true;
                let ts = node.fullsort_state.as_mut().unwrap();
                ts.performsort()?;
                record_group(
                    estate,
                    plan.sort.plan.plan_node_id,
                    false,
                    node.fullsort_state.as_mut().unwrap(),
                );
                node.execution_status = ExecStatus::ReadFullsort;
                break;
            };

            if n_tuples < min_group_size {
                node.fullsort_state
                    .as_mut()
                    .unwrap()
                    .puttupleslot(estate.slot_mut(outer_id), mcx)?;
                n_tuples += 1;
                if n_tuples == min_group_size {
                    set_group_pivot(node, estate.slot_mut(outer_id), mcx)?;
                }
            } else {
                let matched = is_current_group(
                    node.presorted.as_mut().expect("presorted keys prepared"),
                    &mut node.group_pivot,
                    estate.slot_mut(outer_id),
                )?;
                estate.reset_expr_context(node.ps_ExprContext);
                if matched {
                    node.fullsort_state
                        .as_mut()
                        .unwrap()
                        .puttupleslot(estate.slot_mut(outer_id), mcx)?;
                    n_tuples += 1;
                } else {
                    // Group boundary: carry the tuple into the next batch.
                    set_group_pivot(node, estate.slot_mut(outer_id), mcx)?;
                    if node.bounded {
                        node.bound_done = node.bound.min(node.bound_done + n_tuples);
                    }
                    let ts = node.fullsort_state.as_mut().unwrap();
                    ts.performsort()?;
                    record_group(
                        estate,
                        plan.sort.plan.plan_node_id,
                        false,
                        node.fullsort_state.as_mut().unwrap(),
                    );
                    node.execution_status = ExecStatus::ReadFullsort;
                    break;
                }
            }

            if n_tuples > DEFAULT_MAX_FULL_SORT_GROUP_SIZE
                && node.execution_status != ExecStatus::ReadFullsort
            {
                // Likely one large prefix group: switch to presorted prefix
                // mode via a FIFO drain of the sorted batch.
                node.pivot_ctx.clear_slot(&mut node.group_pivot);
                let ts = node.fullsort_state.as_mut().unwrap();
                ts.performsort()?;
                record_group(
                    estate,
                    plan.sort.plan.plan_node_id,
                    false,
                    node.fullsort_state.as_mut().unwrap(),
                );
                if node.fullsort_state.as_ref().unwrap().used_bound() {
                    let current_bound = node.bound - node.bound_done;
                    n_tuples = current_bound.min(n_tuples);
                }
                node.n_fullsort_remaining = n_tuples;
                switch_to_presorted_prefix_mode(node, estate)?;
                break;
            }
        }
    }

    if node.execution_status == ExecStatus::LoadPrefixsort {
        debug_assert!(!node.group_pivot.base().is_empty());
        loop {
            let fetched = fetch_outer(estate)?;
            let Some(outer_id) = fetched else {
                node.outer_node_done = true;
                break;
            };
            let matched = is_current_group(
                node.presorted.as_mut().expect("presorted keys prepared"),
                &mut node.group_pivot,
                estate.slot_mut(outer_id),
            )?;
            estate.reset_expr_context(node.ps_ExprContext);
            if matched {
                node.prefixsort_state
                    .as_mut()
                    .unwrap()
                    .puttupleslot(estate.slot_mut(outer_id), mcx)?;
                n_tuples += 1;
            } else {
                set_group_pivot(node, estate.slot_mut(outer_id), mcx)?;
                break;
            }
        }

        let ts = node.prefixsort_state.as_mut().unwrap();
        ts.performsort()?;
        record_group(
            estate,
            plan.sort.plan.plan_node_id,
            true,
            node.prefixsort_state.as_mut().unwrap(),
        );
        node.execution_status = ExecStatus::ReadPrefixsort;
        if node.bounded {
            node.bound_done = node.bound.min(node.bound_done + n_tuples);
        }
    }

    estate.es_direction = dir;

    let ts = if node.execution_status == ExecStatus::ReadFullsort {
        node.fullsort_state.as_mut().unwrap()
    } else {
        node.prefixsort_state.as_mut().unwrap()
    };
    let slot = estate.slot_mut(node.ps_ResultTupleSlot);
    let got = ts.gettupleslot(forward, false, slot, mcx)?;
    Ok(if got {
        Some(node.ps_ResultTupleSlot)
    } else {
        None
    })
}

/// `ExecEndIncrementalSort` node-local half; the caller ends the outer child.
pub fn exec_end_incremental_sort(node: &mut IncrementalSortState<'_>) {
    node.fullsort_state = None;
    node.prefixsort_state = None;
    node.presorted = None;
    node.ps_ResultTupleDesc = None;
    node.outer_desc = None;
    node.group_pivot.base_mut().tts_tupleDescriptor = None;
    node.transfer_tuple.base_mut().tts_tupleDescriptor = None;
}

mcx::forget_safe_nodrop!(ExecStatus);

// Exempt: all released in exec_end_incremental_sort; pivot_ctx is dropped by
// the query context's reset callback.
mcx::forget_safe_struct!(
    IncrementalSortState<'_> { plan, ps_ExprContext, ps_ResultTupleSlot,
        bounded, bound, sorts_bounded, execution_status, outer_node_done, bound_done,
        n_fullsort_remaining, pivot_ctx;
        ps_ResultTupleDesc, outer_desc, fullsort_state, prefixsort_state,
        group_pivot, transfer_tuple, presorted },
);

/// `ExecReScanIncrementalSort` node-local half.
pub fn exec_rescan_incremental_sort<'mcx>(
    node: &mut IncrementalSortState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    let mcx = estate.es_query_cxt;
    exectuples::exec_clear_tuple(estate.slot_mut(node.ps_ResultTupleSlot), mcx);
    node.pivot_ctx.clear_slot(&mut node.group_pivot);
    exectuples::exec_clear_tuple(&mut node.transfer_tuple, mcx);
    node.outer_node_done = false;
    node.n_fullsort_remaining = 0;
    node.bound_done = 0;
    node.execution_status = ExecStatus::LoadFullsort;
    for sort in [&mut node.fullsort_state, &mut node.prefixsort_state] {
        // a sort made without a bound takes none later, and the other way round
        if let Some(ts) = sort.take_if(|_| node.sorts_bounded != node.bounded) {
            ts.end();
        }
        if let Some(ts) = sort {
            ts.reset()?;
        }
    }
    Ok(())
}

/// The `ExecSetTupleBound` IncrementalSortState arm (execProcnode.c).
pub fn incremental_sort_set_tuple_bound(node: &mut IncrementalSortState<'_>, tuples_needed: i64) {
    if tuples_needed < 0 {
        node.bounded = false;
    } else {
        node.bounded = true;
        node.bound = tuples_needed;
    }
}
