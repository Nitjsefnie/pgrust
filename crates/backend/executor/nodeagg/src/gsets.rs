// nodeAgg.c grouping-sets machinery: phases (top Agg + chain), projected_set rollup emission,
// grouped_cols projection nulling, inter-phase tuplesorts, hashed/AGG_MIXED grouping sets (C's
// phase 0). hashagg spill: C spills per-set (lookup_hash_entries, hashagg_spill_tuple,
// nodeAgg.c:2180-3233).
mod sorted;
pub(crate) use sorted::*;
mod tables;
pub(crate) use tables::*;
mod spill;
pub(crate) use spill::*;
mod init_hash;
pub(crate) use init_hash::*;
mod init;
pub(crate) use init::*;

use core::alloc::Layout;
use std::ptr::NonNull;
use std::rc::Rc;

use ::execexpr::{
    agg_pergroup_null, exec_build_agg_trans_gsets_subplans, exec_build_agg_trans_hashed_subplans,
    exec_build_agg_trans_mixed_subplans, exec_eval_expr, exec_project, exec_qual, AggPerGroup,
    AggTransSpec, EvalSlots, ExprState, GroupedColsCell,
};
use ::execgrouping::TupleHashTable;
use ::executils::{EStateData, ExecSlotId};
use ::mcx::{vec_with_capacity_in, Allocator, Mcx, MemoryContext, PgBox, PgVec};
use ::sort_storage::{LogicalTapeSet, TapeIdx};
use ::tuplesort::{Tuplesort, TUPLESORT_NONE};
use ::types_core::Oid;
use ::types_error::PgResult;
use ::types_fmgr::FmNodePtr;
use ::types_nodes::node_tree::Node;
use ::types_nodes::plannodes::{Agg, Sort};
use ::types_pathnodes::{AGG_HASHED, AGG_MIXED, AGG_PLAIN, AGG_SORTED};
use ::types_portal::params::ParamBind;
use ::types_slot::{SlotData, TupleSlotKind};
use ::types_tuple::TupleDescData;

use crate::AggStateData;

fn droppy_vec<'mcx, T>(mcx: Mcx<'mcx>, cap: usize) -> PgResult<PgVec<'mcx, T>> {
    let mut v: PgVec<'mcx, T> = PgVec::new_in(mcx);
    v.try_reserve(cap)
        .map_err(|_| mcx.oom(cap * core::mem::size_of::<T>()))?;
    Ok(v)
}

pub(crate) struct PerPhaseData<'mcx> {
    aggstrategy: u32,
    num_cols: usize,
    numsets: usize,
    gset_lengths: PgVec<'mcx, usize>,
    grouped_cols: PgVec<'mcx, PgVec<'mcx, i16>>,
    // Indexed by (compare length - 1), C phase->eqfunctions.
    eqfunctions: PgVec<'mcx, Option<PgBox<'mcx, ExprState<'mcx>>>>,
    evaltrans: PgBox<'mcx, ExprState<'mcx>>,
    sortnode: Option<&'mcx Sort<'mcx>>,
}

pub(crate) struct PerHashSetData<'mcx> {
    hashtable: TupleHashTable<'mcx>,
    hashslot: SlotData<'mcx>,
    retrieve_slot: SlotData<'mcx>,
    hash_grp_col_idx_input: PgVec<'mcx, i16>,
    largest_grp_col_idx: i32,
    grouped_cols: PgVec<'mcx, i16>,
    cell: NonNull<NonNull<AggPerGroup>>,
    // u64: execgrouping's packed (start,visited) cursor, whose high-32
    // packing must survive 32-bit wasm.
    hashiter: u64,
    // hash_agg_set_limits' input_groups for this set's hashagg_spill_init
    // calls (C: perhash->aggnode->numGroups).
    num_groups: f64,
    spill: Option<crate::HashAggSpill<'mcx>>,
    refill_trans: PgBox<'mcx, ExprState<'mcx>>,
}

pub(crate) struct HashSetsState<'mcx> {
    perhash: PgVec<'mcx, PerHashSetData<'mcx>>,
    hash_first_slot: SlotData<'mcx>,
    hash_ngroups_limit: u64,
    hash_ngroups_current: u64,
    hash_mem_limit: usize,
    hashentrysize: f64,
    spill_mode: bool,
    ever_spilled: bool,
    tapeset: Option<LogicalTapeSet<'mcx>>,
    hash_batches: PgVec<'mcx, HashAggBatchGs>,
    all_cols_needed: bool,
    max_colno_needed: i32,
    colnos_needed: PgVec<'mcx, bool>,
    rslot: SlotData<'mcx>,
    wslot: SlotData<'mcx>,
    read_buf: PgVec<'mcx, u64>,
    tmp_ctx: MemoryContext,
    table_filled: bool,
    current_set: usize,
    hash_trans: Option<PgBox<'mcx, ExprState<'mcx>>>,
}

struct HashAggBatchGs {
    setno: usize,
    input_tape: TapeIdx,
    used_bits: u32,
    input_card: f64,
}

pub(crate) struct GroupingSetsState<'mcx> {
    phases: PgVec<'mcx, PerPhaseData<'mcx>>,
    current_phase: usize,
    projected_set: i32,
    input_done: bool,
    all_grouped_cols_desc: PgVec<'mcx, i16>,
    _pergroups: PgVec<'mcx, PgVec<'mcx, AggPerGroup>>,
    pergroup_bases: PgVec<'mcx, NonNull<AggPerGroup>>,
    pub(crate) first_slot: SlotData<'mcx>,
    first_stored: bool,
    pending_slot: SlotData<'mcx>,
    slot_mcx: Mcx<'mcx>,
    have_pending: bool,
    sort_in: Option<Tuplesort>,
    sort_out: Option<Tuplesort>,
    sort_slot: SlotData<'mcx>,
    sort_desc: Option<Rc<TupleDescData<'static>>>,
    grouped_cols_cell: NonNull<GroupedColsCell>,
    hash: Option<HashSetsState<'mcx>>,
    mixed: bool,
    in_hash_mode: bool,
}

impl GroupingSetsState<'_> {
    pub(crate) fn grouping_cell(&self) -> NonNull<GroupedColsCell> {
        self.grouped_cols_cell
    }
}

pub(crate) fn exec_agg_gsets<'mcx, F>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
    fetch_outer: &mut F,
) -> PgResult<Option<ExecSlotId>>
where
    F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
{
    let (in_hash, filled) = {
        let gs = node.gsets.as_ref().unwrap();
        (
            gs.in_hash_mode,
            gs.hash.as_ref().is_some_and(|h| h.table_filled),
        )
    };
    if in_hash {
        if !filled {
            agg_fill_hash_table(node, estate, fetch_outer)?;
        }
        return agg_retrieve_hash_table(node, estate);
    }
    agg_retrieve_grouping_sets(node, estate, fetch_outer)
}

// ExecReScanAgg's pure-hashed reuse arm: filled tables and unchanged input only need their
// iterators reset.
pub(crate) fn rescan_hash_reuse(gs: &mut GroupingSetsState<'_>) -> bool {
    if !gs.phases.is_empty() {
        return false;
    }
    let Some(h) = gs.hash.as_mut() else {
        return false;
    };
    if h.ever_spilled {
        return false;
    }
    if h.table_filled {
        h.current_set = 0;
        for ph in h.perhash.iter_mut() {
            ph.hashiter = 0;
        }
    }
    true
}

pub(crate) fn rescan_grouping_sets(gs: &mut GroupingSetsState<'_>) -> PgResult<()> {
    gs.input_done = false;
    gs.projected_set = -1;
    gs.have_pending = false;
    gs.first_stored = false;
    gs.sort_in = None;
    gs.sort_out = None;
    if let Some(h) = gs.hash.as_mut() {
        for ph in h.perhash.iter_mut() {
            ph.hashtable.reset();
            ph.hashiter = 0;
            ph.spill = None;
        }
        h.hash_ngroups_current = 0;
        h.table_filled = false;
        h.current_set = 0;
        h.spill_mode = false;
        h.hash_batches.clear();
        // hashagg_reset_spill_state (nodeAgg.c): a spilled tapeset doesn't survive a rescan.
        if let Some(ts) = h.tapeset.take() {
            ts.close()?;
        }
        h.ever_spilled = false;
    }
    gs.in_hash_mode = gs.phases.is_empty();
    if gs.phases.is_empty() {
        return Ok(());
    }
    initialize_phase(gs, 0)
}

pub(crate) fn end_grouping_sets(gs: &mut GroupingSetsState<'_>) {
    let Some(h) = gs.hash.as_mut() else { return };
    for ph in h.perhash.iter_mut() {
        ph.spill = None;
    }
    h.hash_batches.clear();
    if let Some(ts) = h.tapeset.take() {
        ts.close().expect("hashagg tapeset close");
    }
}
