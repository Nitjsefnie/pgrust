//! `ExecModifyTable`: the rows of the plan, each written; the next RETURNING row, or none when all is done.

use ::executils::{EStateData, ExecSlotId};
use ::tableam_vocab::TM_FailureData;
use ::types_core::Oid;
use ::types_error::PgResult;
use ::types_nodes::nodes_enums::CmdType;
use ::types_rel::{RELKIND_MATVIEW, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION};
use ::types_tuple::itemptr::ItemPointerData;

use super::errors::internal;
use super::state::{interrupts, row_mcx, ModifyNode, RelId, Row, Target, Whole};

pub fn next<'mcx>(
    mt: &mut ModifyNode<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    interrupts()?;
    if estate.es_epq_active {
        return Err(internal(
            "ModifyTable should not be called during EvalPlanQual",
        ));
    }
    if mt.done {
        return Ok(None);
    }
    if !mt.started {
        mt.before_statement(estate)?;
        mt.started = true;
    }
    loop {
        estate.reset_per_tuple_expr_context();
        if let Some(ecxt) = mt.ecxt {
            estate.reset_expr_context(ecxt);
        }
        let mut row = Row {
            plan: ExecSlotId(0),
            deleted: None,
            tmfd: TM_FailureData::default(),
        };
        let returning = if let Some(plan) = mt.pending.take() {
            row.plan = plan;
            mt.merge_not_matched(estate, &mut row)?
        } else {
            let Some(plan) = crate::procnode::exec_proc_node(&mut mt.subplan, estate)? else {
                break;
            };
            row.plan = plan;
            mt.write(estate, &mut row)?
        };
        if returning.is_some() {
            return Ok(returning);
        }
    }
    estate.flush_pending_foreign_inserts()?;
    // a column table takes single rows in bulk, and the triggers must see them
    for r in mt.every() {
        if ::tableam_vocab::is_pgrcolumnar_am_oid(r.rel.rd_rel.relam) {
            ::tableam::table_finish_bulk_insert(&r.rel, 0)?;
        }
    }
    mt.after_statement(estate)?;
    mt.done = true;
    Ok(None)
}

impl<'mcx> ModifyNode<'mcx> {
    fn write(
        &mut self,
        estate: &mut EStateData<'mcx>,
        row: &mut Row,
    ) -> PgResult<Option<ExecSlotId>> {
        let command = self.plan.operation;
        if command == CmdType::CMD_INSERT {
            let id = RelId::Plan(0);
            let slot = self.inserted_row(estate, id, row.plan)?;
            return Ok(self.insert(estate, id, slot, row)?.returning);
        }
        if self.rels.iter().any(|r| r.direct) {
            let id = self.relation_of(estate, row.plan)?.expect("no MERGE");
            if self.r(id).direct {
                return self.returning_direct(estate, id, row.plan).map(Some);
            }
        }
        self.set_recheck_row(estate, row.plan);
        let target = match self.relation_of(estate, row.plan)? {
            Some(id) => self.target_of(estate, id, row.plan)?.map(|t| (id, t)),
            None => None,
        };
        if command == CmdType::CMD_MERGE {
            let (id, target) = match target {
                Some((id, target)) => (id, Some(target)),
                None => (RelId::Plan(0), None),
            };
            return self.merge(estate, id, target, row);
        }
        let (id, mut target) = target.ok_or_else(|| internal("ctid is NULL"))?;
        if command == CmdType::CMD_DELETE {
            return self.delete(estate, id, &mut target, row);
        }
        self.init_update(estate, id)?;
        let old = self.r(id).old.expect("projected");
        match &target {
            Target::Whole(whole) => whole.store(estate, old)?,
            Target::Absent => return Err(internal("wholerow is NULL")),
            Target::Tid(tid) => {
                self.guard(id, *tid, true)?;
                self.fetch(estate, id, *tid, old, "failed to fetch tuple being updated")?;
            }
        }
        let new = self.updated_row(estate, id, row.plan, old)?;
        let returning = self.update(estate, id, &mut target, old, new, row)?;
        if let Target::Tid(tid) = target {
            self.guard(id, tid, false)?;
        }
        Ok(returning)
    }

    /// The relation the plan's row came from: with several, a column names it. `None`: of none, in a MERGE.
    fn relation_of(
        &mut self,
        estate: &mut EStateData<'mcx>,
        plan: ExecSlotId,
    ) -> PgResult<Option<RelId>> {
        if self.oid_column == 0 {
            return Ok(Some(RelId::Plan(0)));
        }
        let mut null = false;
        let column = i32::from(self.oid_column);
        let oid: Oid =
            ::exectuples::slot_getattr(estate.slot_mut(plan), column, &mut null).as_oid();
        if null {
            return match self.plan.operation {
                CmdType::CMD_MERGE => Ok(None),
                _ => Err(internal("tableoid is NULL")),
            };
        }
        if oid != self.last_oid {
            let at = self.rels.iter().position(|r| r.rel.rd_id == oid);
            self.last =
                at.ok_or_else(|| internal(format!("incorrect result relation OID {oid}")))?;
            self.last_oid = oid;
        }
        Ok(Some(RelId::Plan(self.last)))
    }

    /// The old row the plan's row names; `None` for a null.
    fn target_of(
        &self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        plan: ExecSlotId,
    ) -> PgResult<Option<Target<'mcx>>> {
        let r = self.r(id);
        let kind = r.rel.rd_rel.relkind;
        let of = if r.is_foreign() { r.rel.rd_id } else { 0 };
        let table = matches!(
            kind,
            RELKIND_RELATION | RELKIND_MATVIEW | RELKIND_PARTITIONED_TABLE
        );
        if r.rowid == 0 && r.is_foreign() {
            return Ok(Some(Target::Absent));
        }
        let mut null = false;
        let column = i32::from(r.rowid);
        let value = ::exectuples::slot_getattr(estate.slot_mut(plan), column, &mut null);
        if null {
            return match (self.plan.operation, table) {
                (CmdType::CMD_MERGE, _) => Ok(None),
                (_, true) => Err(internal("ctid is NULL")),
                (_, false) => Err(internal("wholerow is NULL")),
            };
        }
        Ok(Some(if table {
            // SAFETY: a tid is a pointer into the plan's row, read at once.
            Target::Tid(unsafe { *(value.as_usize() as *const ItemPointerData) })
        } else {
            // SAFETY: a composite value of the plan's row, which stays until the next is asked for.
            Target::Whole(unsafe { Whole::new(row_mcx(estate), value, of)? })
        }))
    }
}
