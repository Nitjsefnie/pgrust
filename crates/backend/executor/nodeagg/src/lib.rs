// nodeAgg.c, AGG_PLAIN/AGG_SORTED/AGG_HASHED single-grouping-set slice: byval and by-ref transtypes
// (INTERNAL is a byval pointer datum.
#![allow(non_snake_case)]

use core::alloc::Layout;
use std::ptr::NonNull;
use std::rc::Rc;

use ::datum::{Datum, NullableDatum};
use ::execexpr::{
    agg_pergroup_null, exec_build_agg_projection_info_subplans, exec_build_agg_qual_subplans,
    exec_eval_expr, exec_project, exec_qual, AggBind, AggOrderedSpec, AggPerGroup,
    AggPresortedHook, AggTransSpec, EvalSlots, ExprState,
};
use ::execgrouping::TupleHashTable;
use ::executils::{EStateData, EcxtId, ExecSlotId};
use ::hyperloglog::HyperLogLog32;
use ::mcx::{vec_with_capacity_in, Allocator, MemoryContext, PgBox, PgVec};
use ::sort_storage::{LogicalTapeSet, TapeIdx};
use ::tuplesort::{Tuplesort, TUPLESORT_NONE};
use ::types_core::catalog::PROCEDURE_RELATION_ID;
use ::types_core::{Oid, FUNC_MAX_ARGS};
use ::types_error::{PgError, PgResult};
use ::types_fmgr::{AggStateNode, FmNodePtr, FmgrInfo, FunctionCallInfoBaseData, LocalFcinfo};
use ::types_nodes::node_tree::Node;
use ::types_nodes::plannodes::Agg;
use ::types_nodes::primnodes::{Aggref, AGGKIND_NORMAL};
use ::types_nodes::NodeTag;
use ::types_pathnodes::{
    AGGSPLITOP_COMBINE, AGGSPLITOP_DESERIALIZE, AGGSPLITOP_SERIALIZE, AGGSPLITOP_SKIPFINAL,
    AGGSPLIT_FINAL_DESERIAL, AGGSPLIT_INITIAL_SERIAL, AGGSPLIT_SIMPLE, AGG_HASHED, AGG_MIXED,
    AGG_PLAIN, AGG_SORTED,
};
use ::types_slot::{SlotData, TupleSlotKind, EXEC_FLAG_EXPLAIN_ONLY};
use ::types_tuple::htup::MinimalTupleData;
use ::types_tuple::TupleDescData;

pub fn init_seams() {}

mod init;
pub use init::*;
mod close;
pub use close::*;
mod hashed;
use hashed::*;
mod finalize;
use finalize::*;
mod spill;
use spill::*;
mod perhash;
pub use perhash::*;
mod check;
use check::*;
mod ordered;
use ordered::*;
mod pertrans;
use pertrans::*;
mod gsets;
pub use ::execgrouping::GroupKeyKind;

const ACL_EXECUTE: u64 = 1 << 7;
const ACLCHECK_OK: i32 = 0;

pub struct AggStateData<'mcx> {
    pub plan: &'mcx Agg<'mcx>,
    pub ps_ExprContext: EcxtId,
    pub tmpcontext: EcxtId,
    agg_node: NonNull<AggStateNode>,
    pub ps_ResultTupleDesc: Option<Rc<TupleDescData<'static>>>,
    pub ps_ResultTupleSlot: ExecSlotId,
    proj: PgBox<'mcx, ExprState<'mcx>>,
    evaltrans: Option<PgBox<'mcx, ExprState<'mcx>>>,
    evaltrans_spill: Option<PgBox<'mcx, ExprState<'mcx>>>,
    peragg: PgVec<'mcx, PerAggData<'mcx>>,
    trans_init: PgVec<'mcx, NullableDatum>,
    trans_typ: PgVec<'mcx, TransTyp>,
    // Owners of once-allocated arrays.
    _pergroup: PgVec<'mcx, AggPerGroup>,
    pergroup_base: NonNull<AggPerGroup>,
    agg_values_base: NonNull<Datum>,
    agg_nulls_base: NonNull<bool>,
    agg_done: bool,
    skip_final: bool,
    numtrans: usize,
    perhash: Option<PerHashData<'mcx>>,
    persort: Option<PerSortData<'mcx>>,
    gsets: Option<PgBox<'mcx, gsets::GroupingSetsState<'mcx>>>,
    pertrans_sort: PgVec<'mcx, PerTransSortData<'mcx>>,
    qual: Option<PgBox<'mcx, ExprState<'mcx>>>,
    // InstrCountFiltered1 target (HAVING rejections); set by instrument_node.
    pub instr_idx: Option<u32>,
}

const MAX_ORDERED_TRANS_ARGS: usize = 8;

// CHECK_FOR_INTERRUPTS() (miscadmin.h): the flag test inline, ProcessInterrupts
// (the postgres_seams leg) out of line.
#[inline(always)]
pub(crate) fn check_for_interrupts() -> PgResult<()> {
    if init_small::globals::InterruptPending() {
        return check_for_interrupts_slow();
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn check_for_interrupts_slow() -> PgResult<()> {
    postgres_seams::check_for_interrupts::call()
}

#[derive(Clone, Copy)]
pub(crate) struct TransTyp {
    pub(crate) len: i16,
    pub(crate) byval: bool,
}

struct PerSortData<'mcx> {
    first_slot: SlotData<'mcx>,
    pending_slot: SlotData<'mcx>,
    slot_mcx: ::mcx::Mcx<'mcx>,
    // None when numCols == 0 (all keys constant): no boundary, one group.
    eq: Option<PgBox<'mcx, ExprState<'mcx>>>,
    have_pending: bool,
}

struct PerHashData<'mcx> {
    hashtable: TupleHashTable<'mcx>,
    hashslot: SlotData<'mcx>,
    retrieve_slot: SlotData<'mcx>,
    first_slot: SlotData<'mcx>,
    num_cols: usize,
    hash_grp_col_idx_input: PgVec<'mcx, i16>,
    largest_grp_col_idx: i32,
    outer_natts: usize,
    // The steps' pergroup indirection cell (exec_build_agg_trans_hashed).
    pergroup_cell: NonNull<NonNull<AggPerGroup>>,
    hash_ngroups_limit: u64,
    hash_ngroups_current: u64,
    hash_mem_limit: usize,
    table_filled: bool,
    // u64: hashtable mode holds execgrouping's packed (start,visited)
    // cursor (high-32 packing must survive 32-bit wasm).
    hashiter: u64,
    table_ctx: MemoryContext,
    spill: HashSpillState<'mcx>,
}

// The AggState spill slice (nodeAgg.c), single set: `spill` doubles as C's hash_spills[0] and the
// refill loop's local spill.
struct HashSpillState<'mcx> {
    mode: bool,
    ever_spilled: bool,
    tapeset: Option<LogicalTapeSet<'mcx>>,
    spill: Option<HashAggSpill<'mcx>>,
    batches: PgVec<'mcx, HashAggBatch>,
    all_cols_needed: bool,
    max_colno_needed: i32,
    colnos_needed: PgVec<'mcx, bool>,
    rslot: SlotData<'mcx>,
    wslot: SlotData<'mcx>,
    // hashagg_batch_read scratch: one maxaligned minimal-tuple image.
    read_buf: PgVec<'mcx, u64>,
    // hashagg_spill_tuple's transient tuple copy; reset after every write.
    tmp_ctx: MemoryContext,
    input_card: f64,
    used_bits: u32,
    hashentrysize: f64,
}

struct HashAggSpill<'mcx> {
    npartitions: usize,
    partitions: PgVec<'mcx, TapeIdx>,
    ntuples: PgVec<'mcx, i64>,
    hll_card: PgVec<'mcx, HyperLogLog32>,
    mask: u32,
    shift: i32,
}

struct HashAggBatch {
    input_tape: TapeIdx,
    used_bits: u32,
    input_card: f64,
}

struct PerAggData<'mcx> {
    transno: u32,
    aggref: &'mcx Aggref<'mcx>,
    trans_shared: bool,
    finalfn: Option<FmgrInfo>,
    serialfn: Option<FmgrInfo>,
    num_final_args: u16,
    agg_collation: Oid,
    resulttype_len: i16,
    wide_fcinfo: Option<NonNull<LocalFcinfo<FUNC_MAX_ARGS>>>,
    direct_args: PgVec<'mcx, PgBox<'mcx, ExprState<'mcx>>>,
}

/// `ExecAgg` -> `agg_retrieve_direct` (nodeAgg.c), single-group arm: drain the outer child through
/// the transition program, then finalize and project the one result row.
pub fn exec_agg<'mcx, F>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
    mut fetch_outer: F,
) -> PgResult<Option<ExecSlotId>>
where
    F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
{
    check_for_interrupts()?;
    if node.agg_done {
        return Ok(None);
    }
    if node.gsets.is_some() {
        return gsets::exec_agg_gsets(node, estate, &mut fetch_outer);
    }
    if node.plan.aggstrategy == AGG_HASHED {
        if !node
            .perhash
            .as_ref()
            .expect("hashed Agg has perhash")
            .table_filled
        {
            agg_fill_hash_table(node, estate, &mut fetch_outer)?;
        }
        return agg_retrieve_hash_table(node, estate);
    }
    if node.plan.aggstrategy == AGG_SORTED {
        return agg_retrieve_sorted(node, estate, &mut fetch_outer);
    }
    initialize_aggregates(node)?;

    while let Some(outer_id) = fetch_outer(estate)? {
        estate.ecxt_mut(node.tmpcontext).ecxt_outertuple = Some(outer_id);
        let et = node.evaltrans.as_mut().unwrap();
        if trans_needs_driver(et) {
            ::executils::exec_eval_expr_with_subplans(et, estate, node.tmpcontext)?;
        } else {
            let outer_slot = estate.slot_mut(outer_id);
            let mut slots = EvalSlots {
                scan: None,
                inner: None,
                outer: Some(outer_slot),
            };
            exec_eval_expr(et, &mut slots)?;
        }
        if !node.pertrans_sort.is_empty() {
            collect_ordered_input(node, estate, 1)?;
        }
        estate.reset_expr_context(node.tmpcontext);
    }
    plain_finish(node, estate)
}

mcx::forget_safe_nodrop!(TransTyp, HashAggBatch);

// Exempt: all released in exec_end_agg (proj/evaltrans via release_frames.
mcx::forget_safe_struct!(
    PerAggData<'_> { transno, aggref, trans_shared, num_final_args,
        agg_collation, resulttype_len, wide_fcinfo;
        finalfn, serialfn, direct_args },
    PerSortData<'_> { have_pending, slot_mcx; first_slot, pending_slot, eq },
    HashSpillState<'_> { mode, ever_spilled, batches, all_cols_needed,
        max_colno_needed, colnos_needed, read_buf, input_card, used_bits,
        hashentrysize;
        spill, tapeset, rslot, wslot, tmp_ctx },
    PerHashData<'_> { num_cols, hash_grp_col_idx_input, largest_grp_col_idx,
        outer_natts, pergroup_cell, hash_ngroups_limit, hash_ngroups_current,
        hash_mem_limit, table_filled, hashiter, spill;
        hashtable, hashslot, retrieve_slot, first_slot, table_ctx },
    AggStateData<'_> { plan, ps_ExprContext, tmpcontext, agg_node,
        ps_ResultTupleSlot, peragg, trans_init, trans_typ, _pergroup,
        pergroup_base, agg_values_base, agg_nulls_base, agg_done, skip_final, numtrans,
        instr_idx;
        ps_ResultTupleDesc, proj, evaltrans, evaltrans_spill, perhash, persort, gsets,
        pertrans_sort, qual },
);
