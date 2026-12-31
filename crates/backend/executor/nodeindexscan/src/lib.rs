// nodeIndexscan.c.
#![allow(non_snake_case)]

extern crate alloc;

mod reorder;
use reorder::*;
mod runtime;
pub use runtime::*;
mod scankeys;
pub use scankeys::*;
mod init;
pub use init::*;

use core::ptr::NonNull;

use ::datum::Datum;
use ::execexpr::{exec_eval_expr, EvalSlots, ExprState, ParamBind, INDEX_VAR};
use ::execscan::{ScanNode, ScanState};
use ::executils::{exec_recheck_qual_and_reset, EStateData, EcxtId, ExecSlotId};
use ::heaptuple::HeapTuple;
use ::indexam::{
    index_beginscan, index_close, index_endscan, index_getnext_slot, index_markpos, index_rescan,
    index_restrpos, IndexScanDescData,
};
use ::mcx::{Mcx, PgBox, PgVec};
use ::pairingheap::PairingHeap;
use ::tableam::table_slot_callbacks;
use ::tuplesort::{apply_cmp, prepare_sort_support_from_ordering_op, SortSupport, SortSupportInit};
use ::types_error::{PgError, PgResult};
use ::types_nodes::list::NodeList;
use ::types_nodes::plannodes::IndexScan;
use ::types_nodes::NodeTag;
use ::types_rel::{NoLock, Relation};
use ::types_scan::scankey::{
    ScanKeyData, StrategyNumber, SK_ISNULL, SK_ORDER_BY, SK_ROW_END, SK_ROW_HEADER, SK_ROW_MEMBER,
    SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL,
};
use ::types_scan::sdir::ScanDirection;
use ::types_slot::EXEC_FLAG_EXPLAIN_ONLY;

pub fn init_seams() {}

pub struct IndexRuntimeKeyInfo<'mcx> {
    pub scan_key: usize,
    // Which key array scan_key indexes: quals or ORDER BY keys (C stores a
    // pointer into the respective array).
    pub orderby: bool,
    pub row_member: Option<NonNull<ScanKeyData>>,
    pub key_expr: PgBox<'mcx, ExprState<'mcx>>,
    pub key_toastable: bool,
}

pub struct RuntimeKeysState<'mcx> {
    pub keys: PgVec<'mcx, IndexRuntimeKeyInfo<'mcx>>,
    pub ready: bool,
    pub ecxt: EcxtId,
}

/// C IndexArrayKeyInfo: a SAOP qual on a non-amsearcharray AM.
pub struct IndexArrayKeyInfo<'mcx> {
    pub scan_key: usize,
    pub array_expr: PgBox<'mcx, ExprState<'mcx>>,
    pub next_elem: usize,
    pub elem_values: PgVec<'mcx, Datum>,
    pub elem_nulls: PgVec<'mcx, bool>,
}

pub struct ReorderTuple<'mcx> {
    htup: HeapTuple<'mcx>,
    orderbyvals: PgVec<'mcx, Datum>,
    orderbynulls: PgVec<'mcx, bool>,
}

type ReorderCmp<'mcx> = Box<dyn Fn(&ReorderTuple<'mcx>, &ReorderTuple<'mcx>) -> i32 + 'mcx>;

/// ORDER BY (amcanorderbyop) scan state: C's iss_OrderByKeys/iss_SortSupport/
/// iss_OrderByTypByVals/iss_OrderByTypLens/iss_OrderByValues/iss_OrderByNulls/
/// iss_ReorderQueue/iss_ReachedEnd, boxed as one arm.
pub struct OrderByState<'mcx> {
    pub keys: PgVec<'mcx, ScanKeyData>,
    pub orderbyorig: PgVec<'mcx, PgBox<'mcx, ExprState<'mcx>>>,
    pub sort_support: PgVec<'mcx, SortSupport>,
    pub typbyvals: PgVec<'mcx, bool>,
    pub typlens: PgVec<'mcx, i16>,
    pub values: PgVec<'mcx, Datum>,
    pub nulls: PgVec<'mcx, bool>,
    pub queue: PairingHeap<ReorderTuple<'mcx>, ReorderCmp<'mcx>>,
    pub reached_end: bool,
}

pub struct IndexScanState<'mcx> {
    pub ss: ScanState<'mcx>,
    pub indexqualorig: Option<PgBox<'mcx, ExprState<'mcx>>>,
    pub iss_ScanDesc: Option<PgBox<'mcx, IndexScanDescData<'mcx>>>,
    pub iss_RelationDesc: Option<Relation<'mcx>>,
    pub iss_ScanKeys: PgVec<'mcx, ScanKeyData>,
    pub iss_Runtime: Option<PgBox<'mcx, RuntimeKeysState<'mcx>>>,
    pub iss_OrderBy: Option<PgBox<'mcx, OrderByState<'mcx>>>,
    pub iss_OrderDir: ScanDirection,
    pub iss_PlanNodeId: i32,
    pub iss_ParallelAware: bool,
    // Plan's indexid, kept for skeleton re-open (iss_RelationDesc is closed while parked).
    pub iss_IndexOid: ::types_core::Oid,
}

impl<'mcx> ScanNode<'mcx> for IndexScanState<'mcx> {
    #[inline(always)]
    fn ss_mut(&mut self) -> &mut ScanState<'mcx> {
        &mut self.ss
    }

    /// `IndexRecheck`: does the EPQ test tuple meet the original quals?
    fn epq_recheck(&mut self, estate: &mut EStateData<'mcx>, slot: ExecSlotId) -> PgResult<bool> {
        let ecxt = self.ss.ps_ExprContext;
        exec_recheck_qual_and_reset(self.indexqualorig.as_deref_mut(), estate, ecxt, slot)
    }

    /// `IndexNext`.
    fn scan_next(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<bool> {
        if self.iss_OrderBy.is_some() {
            return self.index_next_with_reorder(estate);
        }
        let mcx = estate.es_query_cxt;
        debug_assert!(
            ::types_scan::sdir::ScanDirectionIsForward(estate.es_direction),
            "backward drive below the forward-only run seam (deletion-prep B1)"
        );
        let direction = self.iss_OrderDir;

        if self.iss_ScanDesc.is_none() {
            self.open_scandesc(estate)?;
        }

        let slot_id = self.ss.ss_ScanTupleSlot;
        loop {
            check_for_interrupts()?;
            // SAFETY: written just above when None.
            let scandesc = unsafe { self.iss_ScanDesc.as_deref_mut().unwrap_unchecked() };
            let found = index_getnext_slot(mcx, scandesc, direction, estate.slot_mut(slot_id))?;
            if estate.es_instrument != 0 {
                let n = scandesc.xs_nsearches;
                estate.instr_set_index_nsearches(self.iss_PlanNodeId, n);
            }
            if !found {
                exectuples::exec_clear_tuple(estate.slot_mut(slot_id), mcx);
                return Ok(false);
            }

            // Lossy index: recheck the original quals against the heap tuple (ExecQualAndReset
            // shape).
            if scandesc.xs_recheck {
                let ecxt = self.ss.ps_ExprContext;
                let passes = exec_recheck_qual_and_reset(
                    self.indexqualorig.as_deref_mut(),
                    estate,
                    ecxt,
                    slot_id,
                )?;
                if !passes {
                    estate.instr_count_filtered2(self.ss.instr_idx);
                    continue;
                }
            }
            return Ok(true);
        }
    }
}

impl<'mcx> IndexScanState<'mcx> {
    #[inline(never)]
    fn open_scandesc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()> {
        let mcx = estate.es_query_cxt;
        let snapshot = estate
            .es_snapshot
            .clone()
            .expect("index scan requires es_snapshot");
        let mut scandesc = index_beginscan(
            mcx,
            self.ss
                .ss_currentRelation
                .as_ref()
                .expect("indexscan has a relation"),
            self.iss_RelationDesc.as_ref().expect("index relation open"),
            snapshot,
            self.iss_ScanKeys.len() as i32,
            self.iss_OrderBy
                .as_deref()
                .map_or(0, |ob| ob.keys.len() as i32),
        )?;
        if self.iss_Runtime.as_deref().is_none_or(|r| r.ready) {
            index_rescan(
                &mut scandesc,
                Some(&self.iss_ScanKeys),
                self.iss_OrderBy.as_deref().map(|ob| &ob.keys[..]),
            )?;
        }
        self.iss_ScanDesc = Some(::mcx::alloc_in(mcx, scandesc)?);
        Ok(())
    }
}

#[inline(always)]
fn check_for_interrupts() -> PgResult<()> {
    if init_small::globals::InterruptPending() {
        return postgres_seams::check_for_interrupts::call();
    }
    Ok(())
}

/// `ExecIndexScan`; the reorder arm is cut off at init (ORDER BY).
pub fn exec_index_scan<'mcx>(
    node: &mut IndexScanState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    if node.iss_Runtime.as_deref().is_some_and(|r| !r.ready) {
        exec_rescan_index_scan(node, estate)?;
    }
    execscan::exec_scan(node, estate)
}

/// `ExecEndIndexScan`.
pub fn exec_end_index_scan(node: &mut IndexScanState<'_>) -> PgResult<()> {
    if let Some(scandesc) = node.iss_ScanDesc.take() {
        index_endscan(PgBox::into_inner(scandesc))?;
    }
    if let Some(index_rel) = node.iss_RelationDesc.take() {
        index_close(index_rel, NoLock)?;
    }
    node.indexqualorig = None;
    node.iss_ScanKeys.clear();
    node.iss_Runtime = None;
    node.iss_OrderBy = None;
    Ok(())
}

/// `ExecReScanIndexScan`: runtime keys, reorder-queue flush, index_rescan.
pub fn exec_rescan_index_scan<'mcx>(
    node: &mut IndexScanState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    if let Some(rt) = node.iss_Runtime.as_deref_mut() {
        estate.reset_expr_context(rt.ecxt);
        let (scan_keys, orderby_keys) = (
            &mut node.iss_ScanKeys,
            node.iss_OrderBy.as_deref_mut().map(|ob| &mut ob.keys),
        );
        exec_index_eval_runtime_keys(
            estate,
            rt.ecxt,
            &mut rt.keys,
            scan_keys,
            orderby_keys.map_or(&mut [][..], |k| &mut k[..]),
        )?;
        rt.ready = true;
    }
    let IndexScanState {
        iss_ScanDesc,
        iss_ScanKeys,
        iss_OrderBy,
        ss,
        ..
    } = node;
    if let Some(ob) = iss_OrderBy.as_deref_mut() {
        ob.queue.reset();
        ob.reached_end = false;
    }
    if let Some(scandesc) = iss_ScanDesc.as_deref_mut() {
        index_rescan(
            scandesc,
            Some(iss_ScanKeys),
            iss_OrderBy.as_deref().map(|ob| &ob.keys[..]),
        )?;
    }
    execscan::exec_scan_rescan(ss, estate);
    Ok(())
}

/// `ExecIndexMarkPos`; the EPQ test-tuple arm lands with execMain's EPQState.
pub fn exec_index_mark_pos(node: &mut IndexScanState<'_>) -> PgResult<()> {
    index_markpos(
        node.iss_ScanDesc
            .as_deref_mut()
            .expect("mark before first fetch"),
    )
}

/// `ExecIndexRestrPos`; the EPQ arm lands with execMain's EPQState.
pub fn exec_index_restr_pos(node: &mut IndexScanState<'_>) -> PgResult<()> {
    index_restrpos(
        node.iss_ScanDesc
            .as_deref_mut()
            .expect("restore before first fetch"),
    )
}

// Exempt: droppy owners, all released in exec_end_index_scan.
const _: () = assert!(!core::mem::needs_drop::<ScanDirection>());
mcx::forget_safe_struct!(
    IndexScanState<'_> { ss, iss_PlanNodeId, iss_ParallelAware, iss_IndexOid;
        indexqualorig, iss_ScanDesc, iss_RelationDesc, iss_ScanKeys, iss_Runtime,
        iss_OrderBy, iss_OrderDir },
);
