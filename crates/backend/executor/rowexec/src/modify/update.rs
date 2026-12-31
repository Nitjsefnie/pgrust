//! `ExecUpdate`: one row, to a new version in its table or, when it no longer fits its partition, to another one.

use ::executils::{EStateData, ExecSlotId};
use ::mcx::PgVec;
use ::tableam_vocab::{LockTupleMode, TM_Result, TU_UpdateIndexes};
use ::types_error::PgResult;
use ::types_nodes::nodes_enums::CmdType;
use ::types_nodes::parsenodes::WCOKind;
use ::types_tuple::itemptr::ItemPointerData;

use super::cross::Moved;
use super::errors;
use super::row_triggers::Before;
use super::state::{materialize, row_mcx, ModifyNode, RelId, Row, Target};

/// What `ExecUpdateAct` came to.
pub enum Acted {
    /// Updated in its table; the indexes that need the new version.
    Updated(TU_UpdateIndexes),
    /// Moved to another partition, or kept from it by a trigger.
    Moved(Moved),
    /// Not `TM_Ok`; the lock a recheck takes.
    Failed(TM_Result, LockTupleMode),
}

impl<'mcx> ModifyNode<'mcx> {
    /// `ExecUpdate` of the row in `old`, to the one in `slot`.
    pub(super) fn update(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &mut Target<'mcx>,
        mut old: ExecSlotId,
        mut slot: ExecSlotId,
        row: &mut Row,
    ) -> PgResult<Option<ExecSlotId>> {
        row.tmfd.traversed = false;
        if let Before::Stop(_) = self.prologue(estate, id, target, slot, row)? {
            return Ok(None);
        }
        if row.tmfd.traversed {
            let failure = "failed to re-fetch tuple updated during trigger execution";
            self.fetch(estate, id, target.tid(), old, failure)?;
        }
        let mut indexes = TU_UpdateIndexes::TU_None;
        if self.fires(id, |t| t.trig_update_instead_row) {
            if !self.instead_of_update(estate, id, target, slot)? {
                return Ok(None);
            }
        } else if self.r(id).is_foreign() {
            if !self.write_foreign(estate, id, CmdType::CMD_UPDATE, slot, row.plan)? {
                return Ok(None);
            }
        } else {
            let mut tid = target.tid();
            loop {
                let locked = tid;
                let (result, mode) = match self.act(estate, id, &mut tid, slot, row)? {
                    Acted::Updated(which) => {
                        indexes = which;
                        break;
                    }
                    Acted::Moved(moved) => return Ok(moved.returning),
                    Acted::Failed(result, mode) => (result, mode),
                };
                let Some(newer) = self.newer(estate, id, &mut tid, mode, result, row, "updated")?
                else {
                    return Ok(None);
                };
                self.init_update(estate, id)?;
                self.guard(id, locked, false)?;
                self.guard(id, tid, true)?;
                *target = Target::Tid(tid);
                old = self.r(id).old.expect("projected");
                self.fetch(estate, id, tid, old, "failed to fetch tuple being updated")?;
                slot = self.updated_row(estate, id, newer, old)?;
            }
            *target = Target::Tid(tid);
        }
        self.count(estate);
        self.epilogue(estate, id, target, slot, indexes)?;
        match self.r(id).returning.is_some() {
            true => self
                .returning(
                    estate,
                    id,
                    CmdType::CMD_UPDATE,
                    Some(old),
                    Some(slot),
                    row.plan,
                )
                .map(Some),
            false => Ok(None),
        }
    }

    /// After a write found its row changed (`result`): the newest version locked, and the plan's row for it when it
    /// still qualifies. `None`: the row is left alone.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn newer(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        tid: &mut ItemPointerData,
        mode: LockTupleMode,
        mut result: TM_Result,
        row: &mut Row,
        what: &str,
    ) -> PgResult<Option<ExecSlotId>> {
        let fixed = ::xact::IsolationUsesXactSnapshot();
        let mut slot = None;
        if result == TM_Result::TM_Updated {
            if fixed {
                return Err(errors::concurrent("update"));
            }
            let to = self.recheck_slot(estate, id);
            (result, row.tmfd) = self.lock(estate, id, tid, to, mode, true)?;
            slot = Some(to);
        }
        match (result, slot) {
            (TM_Result::TM_Ok, Some(slot)) => self.recheck(estate, id, slot),
            // changed by this very command, as a join may bring a row twice: the first change stands
            (TM_Result::TM_SelfModified, _) if row.tmfd.cmax == estate.es_output_cid => Ok(None),
            (TM_Result::TM_SelfModified, _) => Err(errors::by_own_trigger(what)),
            (TM_Result::TM_Deleted, None) if fixed => Err(errors::concurrent("delete")),
            (TM_Result::TM_Deleted, _) => Ok(None),
            (_, Some(_)) => Err(errors::status("unexpected table_tuple_lock", result)),
            (_, None) if what == "deleted" => {
                Err(errors::status("unrecognized table_tuple_delete", result))
            }
            _ => Err(errors::status("unrecognized table_tuple_update", result)),
        }
    }

    /// `ExecUpdatePrologue`: never `Before::Newer`.
    pub(super) fn prologue(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &mut Target<'mcx>,
        slot: ExecSlotId,
        row: &mut Row,
    ) -> PgResult<Before> {
        materialize(estate, slot)?;
        self.open_indexes(estate, id, false)?;
        self.before_update(estate, id, target, slot, row)
    }

    /// `ExecUpdateAct`.
    pub(super) fn act(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        tid: &mut ItemPointerData,
        mut slot: ExecSlotId,
        row: &mut Row,
    ) -> PgResult<Acted> {
        let mut mode = LockTupleMode::LockTupleExclusive;
        loop {
            self.prepare(estate, id, CmdType::CMD_UPDATE, slot)?;
            materialize(estate, slot)?;
            let partition = self.r(id).rel.rd_rel.relispartition;
            if !partition || self.fits_partition(estate, id, slot)? {
                break;
            }
            match self.move_row(estate, id, tid, slot, row)? {
                Ok(moved) => return Ok(Acted::Moved(moved)),
                Err((_, Some(again))) => slot = again,
                Err((result, None)) => return Ok(Acted::Failed(result, mode)),
            }
        }
        self.check_options(estate, id, WCOKind::WCO_RLS_UPDATE_CHECK, slot)?;
        self.constraints(estate, id, slot)?;
        let mut indexes = TU_UpdateIndexes::TU_None;
        let result = ::tableam::table_tuple_update(
            estate.es_query_cxt,
            &self.r(id).rel,
            tid,
            &mut estate.es_tupleTable[slot.0 as usize],
            estate.es_output_cid,
            &estate.es_snapshot,
            &estate.es_crosscheck_snapshot,
            true,
            &mut row.tmfd,
            &mut mode,
            &mut indexes,
        )?;
        Ok(match result {
            TM_Result::TM_Ok => Acted::Updated(indexes),
            _ => Acted::Failed(result, mode),
        })
    }

    /// `ExecUpdateEpilogue`.
    pub(super) fn epilogue(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &Target<'mcx>,
        slot: ExecSlotId,
        which: TU_UpdateIndexes,
    ) -> PgResult<()> {
        let mcx = estate.es_query_cxt;
        let mut recheck = PgVec::new_in(mcx);
        let indexes = self.r(id).indexes.as_ref();
        if which != TU_UpdateIndexes::TU_None && indexes.is_some_and(|i| i.num_indices() > 0) {
            self.resolve_updated(estate, id)?;
            let memory = row_mcx(estate);
            let r = self.r_mut(id);
            recheck = ::execindexing::ExecInsertIndexTuples(
                mcx,
                memory,
                r.indexes.as_mut().expect("seen above"),
                &r.rel,
                estate.slot_mut(slot),
                r.updated.as_ref(),
                false,
                None,
                &[],
                which == TU_UpdateIndexes::TU_Summarizing,
            )?;
        }
        self.after_update(estate, id, target, slot, &recheck)?;
        self.check_options(estate, id, WCOKind::WCO_VIEW_CHECK, slot)
    }
}
