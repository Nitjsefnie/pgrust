// nodeMemoize.c.
#![allow(non_snake_case)]

mod init;
pub use init::*;
mod keys;
use keys::*;
mod entries;
use entries::*;

use core::alloc::Layout;
use core::ptr::NonNull;
use std::rc::Rc;

use ::datum::Datum;
use ::execexpr::{exec_eval_expr, exec_qual, EvalSlots, ExprState};
use ::executils::{EStateData, EcxtId, ExecSlotId, RetainedTupleCtx};
use ::mcx::{Allocator, Mcx, MemoryContext, PgBox, PgVec};
use ::types_core::instrument::MemoizeInstrumentation;
use ::types_core::Oid;
use ::types_error::{PgError, PgResult};
use ::types_nodes::plannodes::Memoize;
use ::types_nodes::primnodes::ParamKind;
use ::types_slot::{SlotData, TupleSlotKind, EXEC_FLAG_BACKWARD, EXEC_FLAG_MARK};
use ::types_tuple::{varatt, MinimalTupleData, TupleDescData};

pub fn init_seams() {}

#[inline(always)]
fn cfi() -> PgResult<()> {
    if init_small::globals::InterruptPending() {
        return postgres_seams::check_for_interrupts::call();
    }
    Ok(())
}

const SIZEOF_MEMOIZE_ENTRY: u64 = 24;
const SIZEOF_MEMOIZE_KEY: u64 = 24;
const SIZEOF_MEMOIZE_TUPLE: u64 = 16;

// Cached tuples carry their chain link as an 8-byte prefix ahead of the minimal-tuple image (C's
// separate MemoizeTuple node, collapsed into the same allocation).
const TUPLE_PREFIX: usize = 8;

const INVALID: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct KeyAttr {
    byval: bool,
    len: i16,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MemoStatus {
    CacheLookup,
    FetchNextTuple,
    FillingCache,
    BypassMode,
    EndOfScan,
}

struct CacheEntry {
    params: NonNull<MinimalTupleData>,
    tuplehead: Option<NonNull<u8>>,
    hash: u32,
    complete: bool,
    lru_prev: u32,
    lru_next: u32,
    // Kernel-cached key (byval single-key kernels only.
    key: Datum,
    key_isnull: bool,
}

enum KeyExpr<'mcx> {
    Param(u32),
    Expr(PgBox<'mcx, ExprState<'mcx>>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProbeKernel {
    Expr,
    Int4,
    Int8,
    // Binary-mode single byval key (the LATERAL shape.
    ByvalImage,
}

impl ProbeKernel {
    fn select(nkeys: usize, hashfns: &[Oid], eqfns: &[Oid]) -> ProbeKernel {
        if nkeys == 1 {
            match (hashfns[0], eqfns[0]) {
                (450, 65) => return ProbeKernel::Int4,
                (949, 467) => return ProbeKernel::Int8,
                _ => {}
            }
        }
        ProbeKernel::Expr
    }
}

#[inline(always)]
fn hashint8_fold(key: Datum) -> u32 {
    let val = key.as_i64();
    let lohalf = val as u32;
    let hihalf = (val >> 32) as u32;
    lohalf ^ if val >= 0 { hihalf } else { !hihalf }
}

pub trait MemoizeChild<'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>;
}

pub struct MemoizeState<'mcx> {
    pub plan: &'mcx Memoize<'mcx>,
    pub ps_ExprContext: EcxtId,
    pub ps_ResultTupleDesc: Option<Rc<TupleDescData<'static>>>,
    pub ps_ResultTupleSlot: ExecSlotId,
    mstatus: MemoStatus,
    nkeys: usize,
    tableslot: SlotData<'mcx>,
    probeslot: SlotData<'mcx>,
    param_exprs: PgVec<'mcx, KeyExpr<'mcx>>,
    hash_expr: Option<PgBox<'mcx, ExprState<'mcx>>>,
    eq_expr: Option<PgBox<'mcx, ExprState<'mcx>>>,
    key_attrs: PgVec<'mcx, KeyAttr>,
    kernel: ProbeKernel,
    binary_mode: bool,
    singlerow: bool,
    entries: PgVec<'mcx, Option<CacheEntry>>,
    free_slots: PgVec<'mcx, u32>,
    hashtab: hashbrown::HashTable<u32>,
    built: bool,
    lru_head: u32,
    lru_tail: u32,
    table_ctx: NonNull<MemoryContext>,
    // The result slot's copied image (cache-fill / bypass rows) lives here, one row at a time.
    result_ctx: RetainedTupleCtx,
    mem_used: u64,
    mem_limit: u64,
    entry: u32,
    last_tuple: Option<NonNull<u8>>,
    stats: MemoizeInstrumentation,
}

fn build_hash_table(node: &mut MemoizeState<'_>) -> PgResult<()> {
    reserve_hash_table(&mut node.hashtab, node.plan.est_entries)?;
    node.built = true;
    Ok(())
}

// memoize_create(..., est_entries): the bucket array is an MCXT_ALLOC_HUGE allocation
// (simplehash.h:417-418).
fn reserve_hash_table(hashtab: &mut hashbrown::HashTable<u32>, est_entries: u32) -> PgResult<()> {
    let mut size = est_entries;
    if size == 0 {
        size = 1024;
    }
    let bytes = (size as usize).saturating_mul(core::mem::size_of::<u32>() + 1);
    hashtab
        .try_reserve(size as usize, |_| unreachable!("empty table rehash"))
        .map_err(|_| Box::new(::mcx::oom_named("Memoize hash table", bytes)))
}

fn empty_entry_bytes(params_len: u32) -> u64 {
    SIZEOF_MEMOIZE_ENTRY + SIZEOF_MEMOIZE_KEY + params_len as u64
}

fn cache_tuple_bytes(t_len: u32) -> u64 {
    SIZEOF_MEMOIZE_TUPLE + t_len as u64
}

pub fn exec_memoize<'mcx, C: MemoizeChild<'mcx>>(
    node: &mut MemoizeState<'mcx>,
    outer: &mut C,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    cfi()?;
    estate.reset_expr_context(node.ps_ExprContext);

    match node.mstatus {
        MemoStatus::CacheLookup => {
            debug_assert!(node.entry == INVALID);
            if !node.built {
                build_hash_table(node)?;
            }
            let mut found = false;
            let entry = cache_lookup(node, estate, &mut found)?;

            if found {
                let ix = entry.expect("found entries are never None");
                if node.entries[ix as usize]
                    .as_ref()
                    .expect("live entry")
                    .complete
                {
                    node.stats.cache_hits += 1;
                    let head = node.entries[ix as usize]
                        .as_ref()
                        .expect("live entry")
                        .tuplehead;
                    node.last_tuple = head;
                    node.entry = ix;
                    let Some(t) = head else {
                        node.mstatus = MemoStatus::EndOfScan;
                        return Ok(None);
                    };
                    node.mstatus = MemoStatus::FetchNextTuple;
                    let slot = node.ps_ResultTupleSlot;
                    let mcx = estate.es_query_cxt;
                    // SAFETY: cached image lives until eviction.
                    unsafe {
                        exectuples::exec_store_minimal_tuple_ptr(
                            estate.slot_mut(slot),
                            mcx,
                            tuple_of(t),
                        )
                    };
                    return Ok(Some(slot));
                }
            }
            node.stats.cache_misses += 1;
            if found {
                // Incomplete scans restart from scratch: the outer node
                // gives no ordering guarantee across rescans.
                entry_purge_tuples(node, entry.expect("found entry"));
            }

            let Some(outerslot) = outer.exec_proc(estate)? else {
                if let Some(ix) = entry {
                    node.entries[ix as usize]
                        .as_mut()
                        .expect("live entry")
                        .complete = true;
                }
                node.mstatus = MemoStatus::EndOfScan;
                return Ok(None);
            };
            node.entry = entry.unwrap_or(INVALID);

            if entry.is_none() || !cache_store_tuple(node, estate, outerslot)? {
                node.stats.cache_overflows += 1;
                node.mstatus = MemoStatus::BypassMode;
            } else {
                let ix = node.entry;
                node.entries[ix as usize]
                    .as_mut()
                    .expect("live entry")
                    .complete = node.singlerow;
                node.mstatus = MemoStatus::FillingCache;
            }
            copy_to_result(node, estate, outerslot)
        }
        MemoStatus::FetchNextTuple => {
            debug_assert!(node.entry != INVALID);
            // SAFETY: live chain node of the current entry.
            let next = unsafe { next_of(node.last_tuple.expect("cache-hit cursor")) };
            node.last_tuple = next;
            let Some(t) = next else {
                node.mstatus = MemoStatus::EndOfScan;
                return Ok(None);
            };
            let slot = node.ps_ResultTupleSlot;
            let mcx = estate.es_query_cxt;
            // SAFETY: cached image lives until eviction.
            unsafe {
                exectuples::exec_store_minimal_tuple_ptr(estate.slot_mut(slot), mcx, tuple_of(t))
            };
            Ok(Some(slot))
        }
        MemoStatus::FillingCache => {
            let ix = node.entry;
            debug_assert!(ix != INVALID);
            let Some(outerslot) = outer.exec_proc(estate)? else {
                node.entries[ix as usize]
                    .as_mut()
                    .expect("live entry")
                    .complete = true;
                node.mstatus = MemoStatus::EndOfScan;
                return Ok(None);
            };
            if node.entries[ix as usize]
                .as_ref()
                .expect("live entry")
                .complete
            {
                return Err(Box::new(PgError::error(
                    "cache entry already complete".to_string(),
                )));
            }
            if !cache_store_tuple(node, estate, outerslot)? {
                node.stats.cache_overflows += 1;
                node.mstatus = MemoStatus::BypassMode;
            }
            copy_to_result(node, estate, outerslot)
        }
        MemoStatus::BypassMode => {
            let Some(outerslot) = outer.exec_proc(estate)? else {
                node.mstatus = MemoStatus::EndOfScan;
                return Ok(None);
            };
            copy_to_result(node, estate, outerslot)
        }
        MemoStatus::EndOfScan => Ok(None),
    }
}

fn copy_to_result<'mcx>(
    node: &MemoizeState<'mcx>,
    estate: &mut EStateData<'mcx>,
    outerslot: ExecSlotId,
) -> PgResult<Option<ExecSlotId>> {
    let mcx = estate.es_query_cxt;
    let result = node.ps_ResultTupleSlot;
    let table = &mut estate.es_tupleTable[..];
    let [dst, src] = table
        .get_disjoint_mut([result.0 as usize, outerslot.0 as usize])
        .expect("distinct in-range memoize slot ids");
    // Per-row copy into the result slot: the previous row's image is dead (the parent consumed it
    // before pulling again), and the cache keeps its own copies in table_ctx, so nothing points
    // into result_ctx but the result slot itself.
    node.result_ctx.copy_slot(dst, src, mcx)?;
    Ok(Some(result))
}

pub fn exec_end_memoize(node: &mut MemoizeState<'_>) {
    #[cfg(debug_assertions)]
    {
        let mut mem: u64 = 0;
        for e in node.entries.iter().flatten() {
            // SAFETY: live entry images.
            unsafe {
                mem += empty_entry_bytes(e.params.as_ref().t_len);
                let mut cur = e.tuplehead;
                while let Some(t) = cur {
                    mem += cache_tuple_bytes(tuple_t_len(t));
                    cur = next_of(t);
                }
            }
        }
        debug_assert!(mem == node.mem_used, "memoize memory accounting drift");
    }
    cache_free_all(node);
    node.hashtab = hashbrown::HashTable::new();
    for e in node.param_exprs.iter_mut() {
        if let KeyExpr::Expr(e) = e {
            e.release_frames();
        }
    }
    if let Some(e) = node.hash_expr.as_mut() {
        e.release_frames();
    }
    if let Some(e) = node.eq_expr.as_mut() {
        e.release_frames();
    }
    node.hash_expr = None;
    node.eq_expr = None;
    node.tableslot.base_mut().tts_tupleDescriptor = None;
    node.probeslot.base_mut().tts_tupleDescriptor = None;
    node.ps_ResultTupleDesc = None;
}

/// `ExecReScanMemoize`, cache side.
pub fn exec_rescan_memoize(node: &mut MemoizeState<'_>) {
    node.mstatus = MemoStatus::CacheLookup;
    node.entry = INVALID;
    node.last_tuple = None;
}

/// The `bms_nonempty_difference(outerPlan->chgParam, keyparamids)` purge.
pub fn exec_rescan_memoize_purge(node: &mut MemoizeState<'_>) {
    cache_purge_all(node);
}

pub fn keyparamids<'a>(node: &MemoizeState<'a>) -> &'a ::types_nodes::bitmapset::Bitmapset<'a> {
    &node.plan.keyparamids
}

/// show_memoize_info's stats read.
pub fn memoize_stats(node: &MemoizeState<'_>) -> MemoizeInstrumentation {
    let mut s = node.stats;
    if s.mem_peak == 0 {
        s.mem_peak = node.mem_used;
    }
    s
}

// Exempt: cache memory is released via exec_end_memoize and the table
// context's registered destructor.
mcx::forget_safe_nodrop!(MemoStatus, KeyAttr, ProbeKernel);
mcx::forget_safe_struct!(
    CacheEntry { params, tuplehead, hash, complete, lru_prev, lru_next, key,
        key_isnull },
    MemoizeState<'_> { plan, ps_ExprContext, ps_ResultTupleSlot, mstatus, nkeys,
        key_attrs, kernel, binary_mode, singlerow, entries, free_slots, built,
        lru_head, lru_tail, table_ctx, result_ctx, mem_used, mem_limit, entry, last_tuple;
        ps_ResultTupleDesc, tableslot, probeslot, param_exprs, hash_expr,
        eq_expr, hashtab, stats },
);

#[cfg(test)]
mod tests {
    // simplehash.h:417 SH_ALLOCATE is MCXT_ALLOC_HUGE: an est_entries whose
    // bucket bytes exceed MaxAllocSize (214748365 * 5 > 1 GiB) reserves.
    #[test]
    fn reserve_hash_table_has_no_max_alloc_size_ceiling() {
        let mut t = hashbrown::HashTable::<u32>::new();
        super::reserve_hash_table(&mut t, 214748365).expect("huge reservation");
        assert!(t.capacity() >= 214748365);
        let mut t = hashbrown::HashTable::<u32>::new();
        super::reserve_hash_table(&mut t, 0).expect("default size");
        assert!(t.capacity() >= 1024);
    }
}
