//! `ExecInsert`: one row into a table, a partition or, by a trigger, a view.

use ::executils::{EStateData, ExecSlotId};
use ::mcx::PgVec;
use ::types_core::Oid;
use ::types_error::PgResult;
use ::types_nodes::nodes_enums::CmdType;
use ::types_nodes::parsenodes::WCOKind;
use ::types_nodes::OnConflictAction;

use super::conflict::Conflict;
use super::state::{clear, materialize, row_mcx, ModifyNode, RelId, Row};

/// What an insert came to.
#[derive(Default)]
pub struct Inserted {
    pub returning: Option<ExecSlotId>,
    /// The row as it was inserted, and where; `None` where a trigger or a conflict kept it out.
    pub row: Option<(ExecSlotId, RelId)>,
}

impl<'mcx> ModifyNode<'mcx> {
    pub(super) fn insert(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        slot: ExecSlotId,
        row: &mut Row,
    ) -> PgResult<Inserted> {
        let (id, slot) = match self.router.is_some() {
            true => self.route(estate, slot)?,
            false => (id, slot),
        };
        materialize(estate, slot)?;
        let speculative = self.plan.onConflictAction != OnConflictAction::ONCONFLICT_NONE as u32;
        self.open_indexes(estate, id, speculative)?;
        let before = self.fires(id, |t| t.trig_insert_before_row);
        if before {
            // its function may look for the rows before this one
            estate.flush_pending_foreign_inserts()?;
        }
        if before && !self.insert_triggers(estate, id, slot, false)? {
            return Ok(Inserted::default());
        }
        let recheck = if self.fires(id, |t| t.trig_insert_instead_row) {
            if !self.insert_triggers(estate, id, slot, true)? {
                return Ok(Inserted::default());
            }
            PgVec::new_in(estate.es_query_cxt)
        } else if self.r(id).is_foreign() {
            if !self.write_foreign(estate, id, CmdType::CMD_INSERT, slot, row.plan)? {
                return Ok(Inserted::default());
            }
            PgVec::new_in(estate.es_query_cxt)
        } else {
            match self.store(estate, id, slot, speculative, row)? {
                Conflict::Inserted(recheck) => recheck,
                Conflict::Done(returning) => {
                    return Ok(Inserted {
                        returning,
                        row: None,
                    })
                }
            }
        };
        self.count(estate);
        self.after_insert(estate, id, slot, &recheck)?;
        self.check_options(estate, id, WCOKind::WCO_VIEW_CHECK, slot)?;
        let returning = match self.r(id).returning.is_some() {
            true => Some(self.return_inserted(estate, id, slot, row)?),
            false => None,
        };
        Ok(Inserted {
            returning,
            row: Some((slot, id)),
        })
    }

    /// One more row for the command tag.
    pub(super) fn count(&self, estate: &mut EStateData<'mcx>) {
        estate.es_processed += u64::from(self.plan.canSetTag);
    }

    pub(super) fn open_indexes(
        &mut self,
        estate: &EStateData<'mcx>,
        id: RelId,
        speculative: bool,
    ) -> PgResult<()> {
        let r = self.r_mut(id);
        if r.indexes.is_none() && r.rel.rd_rel.relhasindex {
            let mcx = estate.es_query_cxt;
            r.indexes = Some(::execindexing::ExecOpenIndices(mcx, &r.rel, speculative)?);
        }
        Ok(())
    }

    /// The row checked and written to the table and its indexes.
    fn store(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        slot: ExecSlotId,
        speculative: bool,
        row: &mut Row,
    ) -> PgResult<Conflict<'mcx>> {
        self.prepare(estate, id, CmdType::CMD_INSERT, slot)?;
        let kind = match self.moves() {
            true => WCOKind::WCO_RLS_UPDATE_CHECK,
            false => WCOKind::WCO_RLS_INSERT_CHECK,
        };
        self.check_options(estate, id, kind, slot)?;
        self.constraints(estate, id, slot)?;
        // the routing has seen to it, unless a trigger changed the row since
        let r = self.r(id);
        if r.rel.rd_rel.relispartition
            && (!r.child || self.fires(id, |t| t.trig_insert_before_row))
            && !self.fits_partition(estate, id, slot)?
        {
            return Err(self.misfit(estate, id, slot));
        }
        let mcx = estate.es_query_cxt;
        let indexes = self.r(id).indexes.as_ref();
        let indexed = indexes.is_some_and(|i| i.num_indices() > 0);
        if speculative && indexed {
            return self.insert_unless_conflict(estate, id, slot, row);
        }
        let (cid, memory) = (estate.es_output_cid, row_mcx(estate));
        let r = self.r_mut(id);
        let slot = estate.slot_mut(slot);
        ::tableam::table_tuple_insert(mcx, &r.rel, slot, cid, 0, None)?;
        let recheck = match r.indexes.as_mut().filter(|_| indexed) {
            None => PgVec::<Oid>::new_in(mcx),
            Some(indexes) => ::execindexing::ExecInsertIndexTuples(
                mcx,
                memory,
                indexes,
                &r.rel,
                slot,
                None,
                false,
                None,
                &[],
                false,
            )?,
        };
        Ok(Conflict::Inserted(recheck))
    }

    fn return_inserted(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        slot: ExecSlotId,
        row: &mut Row,
    ) -> PgResult<ExecSlotId> {
        let insert = CmdType::CMD_INSERT;
        let Some(deleted) = row.deleted.take() else {
            return self.returning(estate, id, insert, None, Some(slot), row.plan);
        };
        let old = self.deleted_from_root(estate, id, deleted)?;
        let result = self.returning(estate, id, insert, Some(old), Some(slot), row.plan)?;
        materialize(estate, result)?;
        clear(estate, old);
        clear(estate, deleted);
        Ok(result)
    }
}
