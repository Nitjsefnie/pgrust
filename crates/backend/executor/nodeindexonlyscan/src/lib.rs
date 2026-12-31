// nodeIndexonlyscan.c.
#![allow(non_snake_case)]

extern crate alloc;

mod init;
pub use init::*;

use ::execexpr::{ExprState, INDEX_VAR};
use ::execscan::{ScanNode, ScanState};
use ::executils::{exec_recheck_qual_and_reset, EStateData, ExecSlotId};
use ::indexam::{
    index_beginscan, index_close, index_endscan, index_fetch_heap, index_getnext_tid,
    index_markpos, index_rescan, index_restrpos, IndexScanDescData,
};
use ::mcx::{Allocator, Mcx, PgBox, PgVec};
use ::nbtree::itup::{index_getattr, ITup};
use ::nodeindexscan::{exec_index_build_scan_keys, exec_index_eval_runtime_keys, RuntimeKeysState};
use ::tableam::table_slot_callbacks;
use ::types_core::{AttrNumber, CSTRINGOID, NAMEOID};
use ::types_error::{PgError, PgResult};
use ::types_nodes::plannodes::IndexOnlyScan;
use ::types_rel::{NoLock, Relation};
use ::types_scan::scankey::ScanKeyData;
use ::types_scan::sdir::ScanDirection;
use ::types_slot::{SlotData, TupleSlotKind, EXEC_FLAG_EXPLAIN_ONLY};
use ::types_tuple::itemptr::ItemPointerGetBlockNumber;
use ::types_tuple::TupleDescData;
use ::visibilitymap::VmBuffer;

pub fn init_seams() {}

pub struct IndexOnlyScanState<'mcx> {
    pub ss: ScanState<'mcx>,
    pub recheckqual: Option<PgBox<'mcx, ExprState<'mcx>>>,
    pub ioss_ScanDesc: Option<PgBox<'mcx, IndexScanDescData<'mcx>>>,
    pub ioss_RelationDesc: Option<Relation<'mcx>>,
    pub ioss_ScanKeys: PgVec<'mcx, ScanKeyData>,
    // amcanorderbyop scans: the AM returns tuples in distance order.
    pub ioss_OrderByKeys: PgVec<'mcx, ScanKeyData>,
    pub ioss_Runtime: Option<PgBox<'mcx, RuntimeKeysState<'mcx>>>,
    pub ioss_TableSlot: ExecSlotId,
    pub ioss_OrderDir: ScanDirection,
    pub ioss_NameCStringAttNums: PgBox<'mcx, [AttrNumber]>,
    pub ioss_VMBuffer: VmBuffer,
    pub ioss_PlanNodeId: i32,
    pub ioss_ParallelAware: bool,
    pub ioss_IndexOid: ::types_core::Oid,
}

impl<'mcx> ScanNode<'mcx> for IndexOnlyScanState<'mcx> {
    #[inline(always)]
    fn ss_mut(&mut self) -> &mut ScanState<'mcx> {
        &mut self.ss
    }

    /// `IndexOnlyRecheck` (nodeIndexonlyscan.c): always an error.
    fn epq_recheck(&mut self, _estate: &mut EStateData<'mcx>, _slot: ExecSlotId) -> PgResult<bool> {
        Err(Box::new(PgError::error(
            "EvalPlanQual recheck is not supported in index-only scans",
        )))
    }

    /// `IndexOnlyNext`.
    fn scan_next(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<bool> {
        let mcx = estate.es_query_cxt;
        debug_assert!(
            ::types_scan::sdir::ScanDirectionIsForward(estate.es_direction),
            "backward drive below the forward-only run seam (deletion-prep B1)"
        );
        let direction = self.ioss_OrderDir;

        if self.ioss_ScanDesc.is_none() {
            self.open_scandesc(estate)?;
        }

        let slot_id = self.ss.ss_ScanTupleSlot;
        let table_slot_id = self.ioss_TableSlot;
        let ecxt = self.ss.ps_ExprContext;
        let IndexOnlyScanState {
            ss,
            recheckqual,
            ioss_ScanDesc,
            ioss_VMBuffer,
            ioss_NameCStringAttNums,
            ioss_PlanNodeId,
            ..
        } = self;
        let plan_node_id = *ioss_PlanNodeId;
        loop {
            // SAFETY: written just above when None.
            let scandesc = unsafe { ioss_ScanDesc.as_deref_mut().unwrap_unchecked() };
            let tid = index_getnext_tid(scandesc, direction)?;
            if estate.es_instrument != 0 {
                let n = scandesc.xs_nsearches;
                estate.instr_set_index_nsearches(plan_node_id, n);
            }
            let Some(tid) = tid else {
                exectuples::exec_clear_tuple(estate.slot_mut(slot_id), mcx);
                return Ok(false);
            };
            let mut tuple_from_heap = false;
            check_for_interrupts()?;

            if !::visibilitymap::vm_all_visible(
                ss.ss_currentRelation.as_ref().expect("IOS has a relation"),
                ItemPointerGetBlockNumber(&tid),
                ioss_VMBuffer,
            )? {
                // InstrCountTuples2: EXPLAIN's Heap Fetches.
                if estate.es_instrument != 0 {
                    if let Some(i) = estate.es_instrumentation.get_mut(plan_node_id as usize) {
                        i.ntuples2 += 1.0;
                    }
                }
                if !index_fetch_heap(mcx, scandesc, estate.slot_mut(table_slot_id))? {
                    continue;
                }
                exectuples::exec_clear_tuple(estate.slot_mut(table_slot_id), mcx);
                if scandesc.xs_heap_continue {
                    return Err(non_mvcc_snapshot_error());
                }
                tuple_from_heap = true;
            }

            if let Some(hitup) = scandesc.xs_hitup.as_ref() {
                // StoreIndexTuple: by the descriptor the access method formed it with; the slot's may align a column
                // otherwise. The values point into its scratch, live until the next amgettuple.
                let desc = scandesc.xs_hitupdesc.as_deref();
                let desc = desc.expect("amgettuple published xs_hitup without xs_hitupdesc");
                let slot = estate.slot_mut(slot_id);
                exectuples::exec_clear_tuple(slot, mcx);
                let base = slot.base_mut();
                let (values, nulls) = (&mut base.tts_values[..], &mut base.tts_isnull[..]);
                ::types_tuple::heap_deform_tuple(hitup, desc, values, nulls);
                exectuples::exec_store_virtual_tuple(slot);
            } else {
                let Some(itup) = scandesc.xs_itup else {
                    return Err(no_data_returned());
                };
                let itupdesc = scandesc
                    .xs_itupdesc
                    .as_deref()
                    .expect("amgettuple published xs_itup without xs_itupdesc");
                // SAFETY: xs_itup points at the AM's page-copy buffer, live until the next
                // amgettuple/amendscan on this descriptor.
                unsafe {
                    let (slot, per_tuple_mcx) = estate.slot_and_per_tuple_mcx(slot_id, ecxt);
                    store_index_tuple(
                        slot,
                        mcx,
                        per_tuple_mcx,
                        itup.as_ptr(),
                        itupdesc,
                        ioss_NameCStringAttNums,
                    )
                };
            }

            // the row's address, which a cursor's plan reads for WHERE CURRENT OF
            let rel = ss.ss_currentRelation.as_ref().expect("IOS has a relation");
            let base = estate.slot_mut(slot_id).base_mut();
            (base.tts_tid, base.tts_tableOid) = (scandesc.xs_heaptid, rel.rd_id);

            // Lossy index: recheck the index quals (ExecQualAndReset shape).
            if scandesc.xs_recheck {
                let passes =
                    exec_recheck_qual_and_reset(recheckqual.as_deref_mut(), estate, ecxt, slot_id)?;
                if !passes {
                    // InstrCountFiltered2: EXPLAIN's Rows Removed by Index Recheck.
                    estate.instr_count_filtered2(ss.instr_idx);
                    continue;
                }
            }

            if scandesc.numberOfOrderBys > 0 && scandesc.xs_recheckorderby {
                return Err(lossy_distance_error());
            }

            if !tuple_from_heap {
                let snap = estate
                    .es_snapshot
                    .as_deref()
                    .expect("index-only scan requires es_snapshot");
                predicate_seams::predicate_lock_page::call(
                    ss.ss_currentRelation.as_ref().expect("IOS has a relation"),
                    ItemPointerGetBlockNumber(&tid),
                    snap,
                )?;
            }
            return Ok(true);
        }
    }
}

impl<'mcx> IndexOnlyScanState<'mcx> {
    #[inline(never)]
    fn open_scandesc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()> {
        let mcx = estate.es_query_cxt;
        let snapshot = estate
            .es_snapshot
            .clone()
            .expect("index-only scan requires es_snapshot");
        let mut scandesc = index_beginscan(
            mcx,
            self.ss
                .ss_currentRelation
                .as_ref()
                .expect("IOS has a relation"),
            self.ioss_RelationDesc
                .as_ref()
                .expect("index relation open"),
            snapshot,
            self.ioss_ScanKeys.len() as i32,
            self.ioss_OrderByKeys.len() as i32,
        )?;
        scandesc.xs_want_itup = true;
        if self.ioss_Runtime.as_deref().is_none_or(|r| r.ready) {
            index_rescan(
                &mut scandesc,
                Some(&self.ioss_ScanKeys),
                Some(&self.ioss_OrderByKeys),
            )?;
        }
        self.ioss_ScanDesc = Some(::mcx::alloc_in(mcx, scandesc)?);
        Ok(())
    }
}

#[track_caller]
#[cold]
#[inline(never)]
fn no_data_returned() -> Box<PgError> {
    Box::new(PgError::error(
        "no data returned for index-only scan".to_string(),
    ))
}

#[track_caller]
#[cold]
#[inline(never)]
fn non_mvcc_snapshot_error() -> Box<PgError> {
    Box::new(PgError::error(
        "non-MVCC snapshots are not supported in index-only scans".to_string(),
    ))
}

#[track_caller]
#[cold]
#[inline(never)]
fn lossy_distance_error() -> Box<PgError> {
    Box::new(
        PgError::error("lossy distance functions are not supported in index-only scans")
            .with_sqlstate(::types_error::ERRCODE_FEATURE_NOT_SUPPORTED),
    )
}

#[inline(always)]
fn check_for_interrupts() -> PgResult<()> {
    if init_small::globals::InterruptPending() {
        return postgres_seams::check_for_interrupts::call();
    }
    Ok(())
}

/// `StoreIndexTuple` over btree tuple formats. The deform loop is C's
/// index_deform_tuple; it moves to indextuple.c's unit when that lands.
/// `per_tuple_mcx` is the node's ecxt_per_tuple_memory: C allocates the
/// re-inflated NAME blocks there (reset per row), never in the query context.
///
/// # Safety
/// `itup` must be a live, MAXALIGNed index tuple image matching `itupdesc`.
pub unsafe fn store_index_tuple<'mcx>(
    slot: &mut SlotData<'mcx>,
    mcx: Mcx<'mcx>,
    per_tuple_mcx: Mcx<'_>,
    itup: ITup,
    itupdesc: &TupleDescData<'_>,
    name_cstring_attnums: &[AttrNumber],
) {
    debug_assert_eq!(
        slot.base().tts_tupleDescriptor.as_ref().map(|d| d.natts),
        Some(itupdesc.natts)
    );
    exectuples::exec_clear_tuple(slot, mcx);
    let base = slot.base_mut();
    for attnum in 1..=itupdesc.natts {
        let i = (attnum - 1) as usize;
        let mut isnull = false;
        // SAFETY: attnum in 1..=natts of a matching descriptor.
        let value = unsafe { index_getattr(itup, attnum as AttrNumber, itupdesc, &mut isnull) };
        base.tts_values[i] = value;
        base.tts_isnull[i] = isnull;
    }
    for &attnum in name_cstring_attnums {
        // name_cstring_attnums stores 0-based column indexes.
        let i = attnum as usize;
        if base.tts_isnull[i] {
            continue;
        }
        const NAMEDATALEN: usize = 64;
        let layout = core::alloc::Layout::from_size_align(NAMEDATALEN, 4).expect("name layout");
        let Ok(block) = per_tuple_mcx.allocate(layout) else {
            per_tuple_mcx.oom(NAMEDATALEN);
            unreachable!()
        };
        let dst = block.cast::<u8>().as_ptr();
        let src = base.tts_values[i].as_usize() as *const u8;
        // SAFETY: src is a NUL-terminated cstring from the index tuple.
        unsafe {
            core::ptr::write_bytes(dst, 0, NAMEDATALEN);
            let mut n = 0usize;
            while n < NAMEDATALEN - 1 && *src.add(n) != 0 {
                *dst.add(n) = *src.add(n);
                n += 1;
            }
        }
        base.tts_values[i] = ::datum::Datum::from_usize(dst as usize);
    }
    exectuples::exec_store_virtual_tuple(slot);
}

/// `ExecIndexOnlyScan`.
pub fn exec_index_only_scan<'mcx>(
    node: &mut IndexOnlyScanState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    if node.ioss_Runtime.as_deref().is_some_and(|r| !r.ready) {
        exec_rescan_index_only_scan(node, estate)?;
    }
    execscan::exec_scan(node, estate)
}

/// `ExecEndIndexOnlyScan`.
pub fn exec_end_index_only_scan(node: &mut IndexOnlyScanState<'_>) -> PgResult<()> {
    node.ioss_VMBuffer.release();
    if let Some(scandesc) = node.ioss_ScanDesc.take() {
        index_endscan(PgBox::into_inner(scandesc))?;
    }
    if let Some(index_rel) = node.ioss_RelationDesc.take() {
        index_close(index_rel, NoLock)?;
    }
    node.recheckqual = None;
    node.ioss_ScanKeys.clear();
    node.ioss_OrderByKeys.clear();
    node.ioss_Runtime = None;
    Ok(())
}

/// `ExecReScanIndexOnlyScan`.
pub fn exec_rescan_index_only_scan<'mcx>(
    node: &mut IndexOnlyScanState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    if let Some(rt) = node.ioss_Runtime.as_deref_mut() {
        estate.reset_expr_context(rt.ecxt);
        exec_index_eval_runtime_keys(
            estate,
            rt.ecxt,
            &mut rt.keys,
            &mut node.ioss_ScanKeys,
            &mut node.ioss_OrderByKeys,
        )?;
        rt.ready = true;
    }
    let IndexOnlyScanState {
        ioss_ScanDesc,
        ioss_ScanKeys,
        ioss_OrderByKeys,
        ss,
        ..
    } = node;
    if let Some(scandesc) = ioss_ScanDesc.as_deref_mut() {
        index_rescan(scandesc, Some(ioss_ScanKeys), Some(ioss_OrderByKeys))?;
    }
    execscan::exec_scan_rescan(ss, estate);
    Ok(())
}

/// `ExecIndexOnlyMarkPos`; the EPQ arm lands with execMain's EPQState.
pub fn exec_index_only_mark_pos(node: &mut IndexOnlyScanState<'_>) -> PgResult<()> {
    index_markpos(
        node.ioss_ScanDesc
            .as_deref_mut()
            .expect("mark before first fetch"),
    )
}

/// `ExecIndexOnlyRestrPos`; the EPQ arm lands with execMain's EPQState.
pub fn exec_index_only_restr_pos(node: &mut IndexOnlyScanState<'_>) -> PgResult<()> {
    index_restrpos(
        node.ioss_ScanDesc
            .as_deref_mut()
            .expect("restore before first fetch"),
    )
}

// Exempt: droppy owners, all released in exec_end_index_only_scan.
const _: () = assert!(!core::mem::needs_drop::<ScanDirection>());
mcx::forget_safe_struct!(
    IndexOnlyScanState<'_> { ss, ioss_TableSlot, ioss_PlanNodeId, ioss_ParallelAware, ioss_IndexOid;
        recheckqual, ioss_ScanDesc, ioss_RelationDesc, ioss_ScanKeys,
        ioss_OrderByKeys, ioss_NameCStringAttNums, ioss_Runtime, ioss_OrderDir,
        ioss_VMBuffer },
);
