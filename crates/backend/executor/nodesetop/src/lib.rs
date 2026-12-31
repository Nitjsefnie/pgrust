// nodeSetOp.c (PG18 binary form: outer+inner children, no flag column).
#![allow(non_snake_case)]

use std::rc::Rc;

use ::execgrouping::TupleHashTable;
use ::executils::{EStateData, EcxtId, ExecSlotId};
use ::mcx::{vec_with_capacity_in, PgVec};
use ::tuplesort::{
    apply_sort_comparator_in, prepare_sort_support_from_ordering_op, SortSupport, SortSupportInit,
};
use ::types_error::PgResult;
use ::types_nodes::plannodes::SetOp;
use ::types_pathnodes::{
    SETOPCMD_EXCEPT, SETOPCMD_EXCEPT_ALL, SETOPCMD_INTERSECT, SETOPCMD_INTERSECT_ALL, SETOP_HASHED,
    SETOP_SORTED,
};
use ::types_slot::{SlotData, TupleSlotKind, EXEC_FLAG_BACKWARD, EXEC_FLAG_MARK, EXEC_FLAG_REWIND};
use ::types_tuple::TupleDescData;

pub fn init_seams() {}

mod sorted;
use sorted::*;
#[cfg(test)]
mod tests;

#[repr(C)]
#[derive(Clone, Copy)]
struct SetOpPerGroup {
    num_left: i64,
    num_right: i64,
}

pub struct SetOpState<'mcx> {
    pub plan: &'mcx SetOp<'mcx>,
    pub ps_ExprContext: EcxtId,
    pub ps_ResultTupleDesc: Option<Rc<TupleDescData<'static>>>,
    pub ps_ResultTupleSlot: ExecSlotId,
    setop_done: bool,
    num_output: i64,
    strategy: StrategyState<'mcx>,
}

enum StrategyState<'mcx> {
    Hashed(HashedState<'mcx>),
    Sorted(SortedState<'mcx>),
}

struct HashedState<'mcx> {
    hashtable: TupleHashTable<'mcx>,
    table_ctx: core::ptr::NonNull<::mcx::MemoryContext>,
    table_filled: bool,
    hashiter: u64,
}

struct SortedState<'mcx> {
    sort_keys: PgVec<'mcx, SortSupport>,
    left: PerInput<'mcx>,
    right: PerInput<'mcx>,
    need_init: bool,
}

struct PerInput<'mcx> {
    first_slot: SlotData<'mcx>,
    next: Option<ExecSlotId>,
    need_group: bool,
    num_tuples: i64,
}

/// The ExecInitSetOp child-eflags adjustment: hashed children need no REWIND
/// (ExecReScanSetOp re-walks the built table).
pub fn child_eflags(strategy: u32, eflags: i32) -> i32 {
    if strategy == SETOP_HASHED {
        eflags & !EXEC_FLAG_REWIND
    } else {
        eflags
    }
}

/// `ExecInitSetOp` minus child linkage: the caller inits both children with
/// [`child_eflags`] and passes the outer result type.
pub fn exec_init_set_op<'mcx>(
    node: &'mcx SetOp<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
    outer_desc: &Rc<TupleDescData<'static>>,
    result_desc: Rc<TupleDescData<'static>>,
) -> PgResult<SetOpState<'mcx>> {
    debug_assert!(eflags & (EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK) == 0);
    let mcx = estate.es_query_cxt;
    let num_cols = node.numCols as usize;
    debug_assert!(
        node.cmpColIdx.len() == num_cols
            && node.cmpOperators.len() == num_cols
            && node.cmpCollations.len() == num_cols
            && node.cmpNullsFirst.len() == num_cols
    );
    let ps_ExprContext = estate.exec_assign_expr_context();
    let ps_ResultTupleSlot =
        estate.exec_init_extra_tuple_slot(Some(result_desc.clone()), TupleSlotKind::MinimalTuple);

    let strategy = match node.strategy {
        SETOP_HASHED => {
            debug_assert!(node.numGroups > 0);
            let (eqfuncoids, hashfunctions) =
                ::execgrouping::exec_tuples_hash_prepare(mcx, node.cmpOperators)?;
            let table_ctx = make_table_context(mcx)?;
            let mut hashtable = ::execgrouping::build_tuple_hash_table(
                mcx,
                outer_desc,
                node.cmpColIdx,
                &eqfuncoids,
                &hashfunctions,
                node.cmpCollations,
                node.numGroups.max(1) as usize,
                core::mem::size_of::<SetOpPerGroup>(),
                false,
            )?;
            // C BuildTupleHashTable's tempcxt = the econtext's per-tuple
            // memory (nodeSetOp.c), reset per drained row: probe-time
            // detoasts of compressed by-ref keys must not accumulate in
            // query-lifetime memory.
            // SAFETY: the ExprContext is arena-boxed in the same estate and
            // outlives the table.
            unsafe { hashtable.set_temp_ctx_raw(estate.ecxt(ps_ExprContext).per_tuple_mcx()) };
            StrategyState::Hashed(HashedState {
                hashtable,
                table_ctx,
                table_filled: false,
                hashiter: 0,
            })
        }
        SETOP_SORTED => {
            let mut sort_keys: PgVec<'mcx, SortSupport> = vec_with_capacity_in(mcx, num_cols)?;
            for i in 0..num_cols {
                let init = SortSupportInit {
                    ssup_collation: node.cmpCollations[i],
                    ssup_nulls_first: node.cmpNullsFirst[i],
                    ssup_attno: node.cmpColIdx[i],
                };
                sort_keys.push(prepare_sort_support_from_ordering_op(
                    node.cmpOperators[i],
                    &init,
                )?);
            }
            StrategyState::Sorted(SortedState {
                sort_keys,
                left: new_input(mcx, &result_desc),
                right: new_input(mcx, &result_desc),
                need_init: true,
            })
        }
        other => panic!("ExecInitSetOp (nodeSetOp.c): unrecognized strategy: {other}"),
    };

    Ok(SetOpState {
        plan: node,
        ps_ExprContext,
        ps_ResultTupleDesc: Some(result_desc),
        ps_ResultTupleSlot,
        setop_done: false,
        num_output: 0,
        strategy,
    })
}

fn new_input<'mcx>(mcx: ::mcx::Mcx<'mcx>, desc: &Rc<TupleDescData<'static>>) -> PerInput<'mcx> {
    let first_slot =
        exectuples::make_tuple_table_slot(mcx, TupleSlotKind::MinimalTuple, Some(desc.clone()));
    PerInput {
        first_slot,
        next: None,
        need_group: false,
        num_tuples: 0,
    }
}

fn set_output_count(cmd: u32, num_left: i64, num_right: i64) -> i64 {
    match cmd {
        SETOPCMD_INTERSECT => (num_left > 0 && num_right > 0) as i64,
        SETOPCMD_INTERSECT_ALL => num_left.min(num_right),
        SETOPCMD_EXCEPT => (num_left > 0 && num_right == 0) as i64,
        SETOPCMD_EXCEPT_ALL => (num_left - num_right).max(0),
        other => panic!("unrecognized set op: {other}"),
    }
}

/// `ExecSetOp`.
pub fn exec_set_op<'mcx, FO, FI>(
    node: &mut SetOpState<'mcx>,
    estate: &mut EStateData<'mcx>,
    mut fetch_outer: FO,
    mut fetch_inner: FI,
) -> PgResult<Option<ExecSlotId>>
where
    FO: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
    FI: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
{
    if init_small::globals::InterruptPending() {
        postgres_seams::check_for_interrupts::call()?;
    }
    if node.num_output > 0 {
        node.num_output -= 1;
        return Ok(Some(node.ps_ResultTupleSlot));
    }
    if node.setop_done {
        return Ok(None);
    }
    match node.strategy {
        StrategyState::Hashed(HashedState { table_filled, .. }) => {
            if !table_filled {
                setop_fill_hash_table(node, estate, &mut fetch_outer, &mut fetch_inner)?;
            }
            setop_retrieve_hash_table(node, estate)
        }
        StrategyState::Sorted(_) => {
            setop_retrieve_sorted(node, estate, &mut fetch_outer, &mut fetch_inner)
        }
    }
}

fn emit_group_tuple<'mcx>(
    first_slot: &mut SlotData<'mcx>,
    result_id: ExecSlotId,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    let mcx = estate.es_query_cxt;
    let tup = exectuples::exec_fetch_slot_minimal_tuple(first_slot, mcx, mcx)?;
    let ptr = match tup {
        exectuples::FetchedMinimalTuple::Slot(t, _) => t,
        exectuples::FetchedMinimalTuple::Copied(_) => {
            unreachable!("group first slot was materialized by exec_copy_slot")
        }
    };
    let result_slot = estate.slot_mut(result_id);
    // SAFETY: the image lives in first_slot until the next group load, and the result slot is
    // re-stored before every emit (no stale reads).
    unsafe { exectuples::exec_store_minimal_tuple_ptr(result_slot, mcx, ptr) };
    Ok(())
}

fn pergroup(hashtable: &TupleHashTable<'_>, ix: u32) -> core::ptr::NonNull<SetOpPerGroup> {
    hashtable
        .entry_additional(ix)
        .expect("SetOp hash table carries pergroup space")
        .cast::<SetOpPerGroup>()
}

fn make_table_context(mcx: ::mcx::Mcx<'_>) -> PgResult<core::ptr::NonNull<::mcx::MemoryContext>> {
    use ::mcx::Allocator;
    let layout = core::alloc::Layout::new::<::mcx::MemoryContext>();
    let raw = mcx.allocate(layout).map_err(|_| mcx.oom(layout.size()))?;
    let p: core::ptr::NonNull<::mcx::MemoryContext> = raw.cast();
    // SAFETY: fresh allocation of the exact layout.
    unsafe { p.write(mcx.context().new_child_bump("SetOp hash table")) };
    // SAFETY: fires exactly once, before the arena bytes are reclaimed.
    mcx.context()
        .register_reset_callback(move || unsafe { core::ptr::drop_in_place(p.as_ptr()) });
    Ok(p)
}

fn setop_fill_hash_table<'mcx, FO, FI>(
    node: &mut SetOpState<'mcx>,
    estate: &mut EStateData<'mcx>,
    fetch_outer: &mut FO,
    fetch_inner: &mut FI,
) -> PgResult<()>
where
    FO: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
    FI: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
{
    let mcx = estate.es_query_cxt;
    let ecxt = node.ps_ExprContext;
    let mut have_tuples = false;
    while let Some(outer_id) = fetch_outer(estate)? {
        have_tuples = true;
        {
            let StrategyState::Hashed(hs) = &mut node.strategy else {
                unreachable!()
            };
            let outer_slot = estate.slot_mut(outer_id);
            let hash = hs.hashtable.hash_slot(outer_slot)?;
            // SAFETY: table_ctx lives until the query context resets.
            let table_mcx = unsafe { hs.table_ctx.as_ref() }.mcx();
            let (ix, isnew) = hs
                .hashtable
                .lookup(outer_slot, hash, Some(table_mcx), mcx)?;
            let ix = ix.expect("creating lookup always yields an entry");
            let pg = pergroup(&hs.hashtable, ix);
            // SAFETY: the additional block is maxaligned and sized for SetOpPerGroup (execgrouping
            // contract).
            unsafe {
                if isnew {
                    pg.write(SetOpPerGroup {
                        num_left: 0,
                        num_right: 0,
                    });
                }
                (*pg.as_ptr()).num_left += 1;
            }
        }
        estate.reset_expr_context(ecxt);
    }

    if have_tuples {
        while let Some(inner_id) = fetch_inner(estate)? {
            {
                let StrategyState::Hashed(hs) = &mut node.strategy else {
                    unreachable!()
                };
                let inner_slot = estate.slot_mut(inner_id);
                let hash = hs.hashtable.hash_slot(inner_slot)?;
                let (ix, _) = hs.hashtable.lookup(inner_slot, hash, None, mcx)?;
                if let Some(ix) = ix {
                    // SAFETY: pergroup was initialized when the entry was created in the outer
                    // pass.
                    unsafe { (*pergroup(&hs.hashtable, ix).as_ptr()).num_right += 1 };
                }
            }
            estate.reset_expr_context(ecxt);
        }
    }

    let StrategyState::Hashed(hs) = &mut node.strategy else {
        unreachable!()
    };
    hs.table_filled = true;
    hs.hashiter = 0;
    Ok(())
}

fn setop_retrieve_hash_table<'mcx>(
    node: &mut SetOpState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    let mcx = estate.es_query_cxt;
    while !node.setop_done {
        if init_small::globals::InterruptPending() {
            postgres_seams::check_for_interrupts::call()?;
        }
        let (counts, tup) = {
            let StrategyState::Hashed(hs) = &mut node.strategy else {
                unreachable!()
            };
            let Some(ix) = hs.hashtable.iterate(&mut hs.hashiter) else {
                node.setop_done = true;
                return Ok(None);
            };
            // SAFETY: pergroup was initialized during fill.
            let counts = unsafe { pergroup(&hs.hashtable, ix).as_ptr().read() };
            (counts, hs.hashtable.entry_tuple(ix))
        };
        node.num_output = set_output_count(node.plan.cmd, counts.num_left, counts.num_right);
        if node.num_output > 0 {
            node.num_output -= 1;
            let result_slot = estate.slot_mut(node.ps_ResultTupleSlot);
            // SAFETY: entry images live in the query context for the table's lifetime.
            unsafe { exectuples::exec_store_minimal_tuple_ptr(result_slot, mcx, tup) };
            return Ok(Some(node.ps_ResultTupleSlot));
        }
    }
    exectuples::exec_clear_tuple(estate.slot_mut(node.ps_ResultTupleSlot), mcx);
    Ok(None)
}

/// `ExecEndSetOp` node-local half; the caller ends both children.
pub fn exec_end_set_op(node: &mut SetOpState<'_>) {
    node.ps_ResultTupleDesc = None;
    match &mut node.strategy {
        StrategyState::Hashed(h) => h.hashtable.release(),
        StrategyState::Sorted(s) => {
            s.left.first_slot.base_mut().tts_tupleDescriptor = None;
            s.right.first_slot.base_mut().tts_tupleDescriptor = None;
        }
    }
}

const _: () = assert!(!core::mem::needs_drop::<SortSupport>());

mcx::forget_safe_struct!(
    SetOpState<'_> { plan, ps_ExprContext, ps_ResultTupleSlot, setop_done,
        num_output; ps_ResultTupleDesc, strategy },
);

/// `ExecReScanSetOp` node-local half.
pub fn exec_rescan_set_op<'mcx>(
    node: &mut SetOpState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> bool {
    let mcx = estate.es_query_cxt;
    exectuples::exec_clear_tuple(estate.slot_mut(node.ps_ResultTupleSlot), mcx);
    node.setop_done = false;
    node.num_output = 0;
    match &mut node.strategy {
        StrategyState::Hashed(hs) => {
            hs.hashiter = 0;
            false
        }
        StrategyState::Sorted(st) => {
            st.need_init = true;
            true
        }
    }
}

/// `ExecReScanSetOp` chgParam-nonnull arm: stored groups are stale.
pub fn exec_rescan_set_op_chg<'mcx>(node: &mut SetOpState<'mcx>, estate: &mut EStateData<'mcx>) {
    let mcx = estate.es_query_cxt;
    exectuples::exec_clear_tuple(estate.slot_mut(node.ps_ResultTupleSlot), mcx);
    node.setop_done = false;
    node.num_output = 0;
    match &mut node.strategy {
        StrategyState::Hashed(hs) => {
            hs.hashiter = 0;
            // C nodeSetOp.c:724-730: MemoryContextReset(tableContext) +
            // ResetTupleHashTable, freeing the prior generation's entries.
            // SAFETY: table_ctx lives until the query context resets; no
            // entry image is reachable once the table is reset.
            unsafe { hs.table_ctx.as_mut() }.reset();
            hs.hashtable.reset();
            hs.table_filled = false;
        }
        StrategyState::Sorted(st) => st.need_init = true,
    }
}
