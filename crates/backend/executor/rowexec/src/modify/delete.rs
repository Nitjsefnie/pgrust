//! `ExecDelete`: one row, for a DELETE or as the first half of a move to another partition.

use ::executils::{EStateData, ExecSlotId};
use ::tableam_vocab::{LockTupleMode, TM_Result};
use ::types_error::PgResult;
use ::types_nodes::nodes_enums::CmdType;
use ::types_tuple::itemptr::ItemPointerData;

use super::row_triggers::Before;
use super::state::{clear, materialize, ModifyNode, RelId, Row, Target};

/// What the deletion of a row that moves came to.
pub enum Deleted {
    Done,
    /// It did not happen. The plan's row for a newer version of the row, if there is one to try again with.
    Not(TM_Result, Option<ExecSlotId>),
}

impl<'mcx> ModifyNode<'mcx> {
    pub(super) fn delete(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &mut Target<'mcx>,
        row: &mut Row,
    ) -> PgResult<Option<ExecSlotId>> {
        let Deleted::Done = self.remove(estate, id, target, row, false)? else {
            return Ok(None);
        };
        self.count(estate);
        self.after_delete(estate, id, target, false)?;
        if self.r(id).returning.is_none() {
            return Ok(None);
        }
        let slot = match self.r(id).is_foreign() {
            true => self.returning_row(estate, id),
            false => self.deleted_row(estate, id, target)?,
        };
        let delete = CmdType::CMD_DELETE;
        let result = self.returning(estate, id, delete, Some(slot), None, row.plan)?;
        materialize(estate, result)?;
        clear(estate, slot);
        Ok(Some(result))
    }

    /// The first half of a move: a RETURNING list that names OLD gets the row by `row.deleted`.
    pub(super) fn delete_moving(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        tid: &mut ItemPointerData,
        row: &mut Row,
    ) -> PgResult<Deleted> {
        let mut target = Target::Tid(*tid);
        let deleted = self.remove(estate, id, &mut target, row, true)?;
        *tid = target.tid();
        if let Deleted::Done = deleted {
            self.after_delete(estate, id, &target, true)?;
            if self.returns_old(id) {
                let slot = self.deleted_row(estate, id, &target)?;
                row.deleted = Some(self.deleted_to_root(estate, id, slot)?);
            }
        }
        Ok(deleted)
    }

    fn deleted_row(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &Target<'mcx>,
    ) -> PgResult<ExecSlotId> {
        let slot = self.returning_row(estate, id);
        match target {
            Target::Whole(whole) => whole.store(estate, slot)?,
            Target::Absent => unreachable!("its wrapper returned it"),
            Target::Tid(tid) => {
                let failure = "failed to fetch deleted tuple for DELETE RETURNING";
                self.fetch(estate, id, *tid, slot, failure)?;
            }
        }
        Ok(slot)
    }

    /// `ExecDeleteAct`.
    pub(super) fn delete_tuple(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        tid: ItemPointerData,
        row: &mut Row,
        moving: bool,
    ) -> PgResult<TM_Result> {
        ::tableam::table_tuple_delete(
            estate.es_query_cxt,
            &self.r(id).rel,
            &tid,
            estate.es_output_cid,
            &estate.es_snapshot,
            &estate.es_crosscheck_snapshot,
            true,
            &mut row.tmfd,
            moving,
        )
    }

    /// The triggers before it and the deletion itself.
    fn remove(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &mut Target<'mcx>,
        row: &mut Row,
        moving: bool,
    ) -> PgResult<Deleted> {
        match self.before_delete(estate, id, target, row, moving)? {
            Before::Write => {}
            Before::Stop(result) => return Ok(Deleted::Not(result, None)),
            Before::Newer(newer) => return Ok(Deleted::Not(TM_Result::TM_Ok, Some(newer))),
        }
        if self.fires(id, |t| t.trig_delete_instead_row) {
            return Ok(match self.instead_of_delete(estate, id, target)? {
                true => Deleted::Done,
                false => Deleted::Not(TM_Result::TM_Ok, None),
            });
        }
        if self.r(id).is_foreign() {
            let slot = self.returning_row(estate, id);
            clear(estate, slot);
            let done = self.write_foreign(estate, id, CmdType::CMD_DELETE, slot, row.plan)?;
            return Ok(match done {
                true => Deleted::Done,
                false => Deleted::Not(TM_Result::TM_Ok, None),
            });
        }
        let mut tid = target.tid();
        loop {
            let result = self.delete_tuple(estate, id, tid, row, moving)?;
            if result == TM_Result::TM_Ok {
                *target = Target::Tid(tid);
                return Ok(Deleted::Done);
            }
            let mode = LockTupleMode::LockTupleExclusive;
            let newer = self.newer(estate, id, &mut tid, mode, result, row, "deleted")?;
            if newer.is_none() || moving {
                *target = Target::Tid(tid);
                return Ok(Deleted::Not(result, newer));
            }
        }
    }
}
