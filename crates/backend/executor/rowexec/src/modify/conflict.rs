//! INSERT .. ON CONFLICT: the speculative insertion, and the UPDATE of the row in its way.

use ::executils::{EStateData, ExecSlotId};
use ::mcx::PgVec;
use ::tableam_vocab::TM_Result;
use ::types_core::{Oid, TransactionId};
use ::types_error::PgResult;
use ::types_nodes::parsenodes::WCOKind;
use ::types_tuple::itemptr::{ItemPointerData, ItemPointerSetInvalid};

use super::errors;
use super::state::{clear, interrupts, materialize, row_mcx, two, ModifyNode, RelId, Row, Target};

/// What an insertion came to.
pub enum Conflict<'mcx> {
    /// It stands; the indexes whose deferred constraints are to be checked again.
    Inserted(PgVec<'mcx, Oid>),
    /// Another row was in its way: the RETURNING row of its UPDATE, if any.
    Done(Option<ExecSlotId>),
}

const DUPLICATE: &str = "Ensure that no rows proposed for insertion within the same command have duplicate constrained values.";

impl<'mcx> ModifyNode<'mcx> {
    pub(super) fn insert_unless_conflict(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        slot: ExecSlotId,
        row: &mut Row,
    ) -> PgResult<Conflict<'mcx>> {
        loop {
            interrupts()?;
            if let Some(tid) = self.conflicting(estate, id, slot)? {
                let returning = if self.on_conflict_update() {
                    match self.update_conflicting(estate, id, tid, slot, row)? {
                        Some(done) => done,
                        None => continue,
                    }
                } else {
                    self.check_tid_visible(estate, id, tid)?;
                    None
                };
                if let Some(i) = self.instr {
                    estate.es_instrumentation[i as usize].ntuples2 += 1.0;
                }
                return Ok(Conflict::Done(returning));
            }
            if let Some(recheck) = self.insert_speculatively(estate, id, slot)? {
                return Ok(Conflict::Inserted(recheck));
            }
        }
    }

    /// `ExecCheckIndexConstraints`: a committed row in the way of the one in `slot`.
    fn conflicting(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        slot: ExecSlotId,
    ) -> PgResult<Option<ItemPointerData>> {
        let scratch = self.returning_row(estate, id);
        let (mcx, memory) = (estate.es_query_cxt, row_mcx(estate));
        let mut nowhere = ItemPointerData::default();
        ItemPointerSetInvalid(&mut nowhere);
        let mut found = nowhere;
        let r = self.r_mut(id);
        let indexes = r.indexes.as_mut().expect("the relation has indexes");
        let [slot, scratch] = two(estate, slot, scratch);
        let free = ::execindexing::ExecCheckIndexConstraints(
            mcx,
            memory,
            indexes,
            &r.rel,
            slot,
            scratch,
            &nowhere,
            &r.arbiters,
            &mut found,
        )?;
        Ok((!free).then_some(found))
    }

    /// `None` when another session inserted a conflicting row meanwhile.
    fn insert_speculatively(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        slot: ExecSlotId,
    ) -> PgResult<Option<PgVec<'mcx, Oid>>> {
        let (mcx, memory, cid) = (estate.es_query_cxt, row_mcx(estate), estate.es_output_cid);
        let xid = ::xact::GetCurrentTransactionId()?;
        let token = ::lmgr::SpeculativeInsertionLockAcquire(xid)?;
        let r = self.r_mut(id);
        let indexes = r.indexes.as_mut().expect("the relation has indexes");
        let slot = estate.slot_mut(slot);
        ::tableam::table_tuple_insert_speculative(mcx, &r.rel, slot, cid, 0, None, token)?;
        let mut conflict = false;
        let recheck = ::execindexing::ExecInsertIndexTuples(
            mcx,
            memory,
            indexes,
            &r.rel,
            slot,
            None,
            true,
            Some(&mut conflict),
            &r.arbiters,
            false,
        )?;
        ::tableam::table_tuple_complete_speculative(mcx, &r.rel, slot, token, !conflict)?;
        ::lmgr::SpeculativeInsertionLockRelease(xid)?;
        Ok((!conflict).then_some(recheck))
    }

    /// `ExecOnConflictUpdate`: `None` when the row in the way changed meanwhile and the insertion starts over.
    fn update_conflicting(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        mut tid: ItemPointerData,
        excluded: ExecSlotId,
        row: &mut Row,
    ) -> PgResult<Option<Option<ExecSlotId>>> {
        let set = self.r(id).conflict.as_ref().expect("DO UPDATE");
        let (existing, new) = (set.existing, set.new);
        let mode = self.update_lock(estate, id)?;
        let fixed = ::xact::IsolationUsesXactSnapshot();
        match self.lock(estate, id, &mut tid, existing, mode, false)?.0 {
            TM_Result::TM_Ok => {}
            TM_Result::TM_Invisible => {
                return Err(match own_row(estate, existing)? {
                    true => errors::second_time("ON CONFLICT DO UPDATE", DUPLICATE),
                    false => errors::internal("attempted to lock invisible tuple"),
                })
            }
            TM_Result::TM_SelfModified => {
                return Err(errors::internal("unexpected self-updated tuple"))
            }
            TM_Result::TM_Updated if fixed => return Err(errors::concurrent("update")),
            TM_Result::TM_Deleted if fixed => return Err(errors::concurrent("delete")),
            TM_Result::TM_Updated | TM_Result::TM_Deleted => {
                clear(estate, existing);
                return Ok(None);
            }
            other => return Err(errors::status("unrecognized table_tuple_lock", other)),
        }
        self.check_visible(estate, id, existing)?;
        self.check_options(estate, id, WCOKind::WCO_RLS_CONFLICT_CHECK, existing)?;
        self.check_options(estate, id, WCOKind::WCO_VIEW_CONFLICT_CHECK, existing)?;
        let ecxt = self.expr_context(estate);
        let e = estate.ecxt_mut(ecxt);
        (e.ecxt_scantuple, e.ecxt_innertuple, e.ecxt_outertuple) =
            (Some(existing), Some(excluded), None);
        let set = self.r_mut(id).conflict.as_mut().expect("DO UPDATE");
        if !::executils::exec_qual_with_subplans(set.only.as_deref_mut(), estate, ecxt)? {
            clear(estate, existing);
            estate.instr_count_filtered1(self.instr);
            return Ok(Some(None));
        }
        super::project::update(estate, &mut set.set, ecxt, existing, existing, new)?;
        let mut target = Target::Tid(tid);
        let returning = self.update(estate, id, &mut target, existing, new, row)?;
        if let Some(slot) = returning.filter(|_| self.returns_old(id)) {
            materialize(estate, slot)?;
        }
        clear(estate, existing);
        Ok(Some(returning))
    }

    /// `ExecCheckTIDVisible`.
    fn check_tid_visible(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        tid: ItemPointerData,
    ) -> PgResult<()> {
        if !::xact::IsolationUsesXactSnapshot() {
            return Ok(());
        }
        let slot = self.returning_row(estate, id);
        let failure = "failed to fetch conflicting tuple for ON CONFLICT";
        self.fetch(estate, id, tid, slot, failure)?;
        self.check_visible(estate, id, slot)?;
        clear(estate, slot);
        Ok(())
    }

    /// `ExecCheckTupleVisible`.
    fn check_visible(
        &self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        slot: ExecSlotId,
    ) -> PgResult<()> {
        if !::xact::IsolationUsesXactSnapshot() {
            return Ok(());
        }
        let row = &mut estate.es_tupleTable[slot.0 as usize];
        let rel = &self.r(id).rel;
        if ::tableam::table_tuple_satisfies_snapshot(rel, row, &estate.es_snapshot)?
            || own_row(estate, slot)?
        {
            return Ok(());
        }
        Err(errors::concurrent("update"))
    }
}

/// The row in `slot` was inserted by this transaction.
fn own_row(estate: &EStateData<'_>, slot: ExecSlotId) -> PgResult<bool> {
    let mut null = false;
    let column = ::types_tuple::htup::MinTransactionIdAttributeNumber;
    let xmin = ::exectuples::slot_getsysattr(estate.slot(slot), column, &mut null)?;
    let xmin = xmin.as_usize() as TransactionId;
    Ok(::xact::TransactionIdIsCurrentTransactionId(xmin))
}
