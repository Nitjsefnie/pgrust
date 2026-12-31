//! The rows of a foreign table, which its wrapper writes (the `ri_FdwRoutine` arms of nodeModifyTable.c).

use ::executils::{EStateData, ExecSlotId};
use ::nodemodifytable::FdwModifyRoutine;
use ::types_error::PgResult;
use ::types_nodes::list::NodeList;
use ::types_nodes::nodes_enums::CmdType;
use ::types_rel::RELKIND_FOREIGN_TABLE;
use ::types_trigger::{TRIGGER_EVENT_DELETE, TRIGGER_EVENT_INSERT, TRIGGER_EVENT_UPDATE};

use super::errors::internal;
use super::init::list_at;
use super::state::{row_mcx, ModifyNode, RelId, ResultRel, Target};

/// `ri_FdwRoutine` and `ri_FdwState`, which the executor's state holds: another write's triggers may read the table too.
pub struct Foreign {
    routine: &'static FdwModifyRoutine,
    state: Option<u32>,
}

impl Foreign {
    fn new(
        estate: &mut EStateData<'_>,
        routine: &'static FdwModifyRoutine,
        state: Option<Box<dyn core::any::Any>>,
    ) -> Foreign {
        let state = state.map(|state| estate.register_foreign_modify(state, routine.flush));
        Foreign { routine, state }
    }
}

impl<'mcx> ResultRel<'mcx> {
    pub fn is_foreign(&self) -> bool {
        self.rel.rd_rel.relkind == RELKIND_FOREIGN_TABLE
    }

    fn routine(&self, estate: &EStateData<'mcx>) -> PgResult<&'static FdwModifyRoutine> {
        let relid = self.rel.rd_id;
        let kind =
            ::foreigncmds_seams::get_fdw_routine_by_rel_id::call(estate.es_query_cxt, relid)?;
        ::nodemodifytable::fdw_modify_routine(kind)
            .ok_or_else(|| internal("the foreign-data wrapper writes no rows"))
    }
}

/// A row of the slot as a heap tuple, for the triggers after the row.
macro_rules! tuple {
    ($estate:expr, $row:expr, $slot:expr) => {{
        let mcx = $estate.es_query_cxt;
        ::exectuples::exec_fetch_slot_heap_tuple($estate.slot_mut($slot), true, mcx, $row)?
    }};
}

fn image<'a>(
    of: &'a ::exectuples::FetchedHeapTuple<'_, '_, '_>,
) -> &'a ::types_tuple::HeapTupleData<'a> {
    match of {
        ::exectuples::FetchedHeapTuple::Slot(t) => t,
        ::exectuples::FetchedHeapTuple::Copied(t) => t,
    }
}

impl<'mcx> ModifyNode<'mcx> {
    /// `BeginForeignModify` for the plan's relations, but those a Foreign Scan writes itself.
    pub(super) fn begin_foreign(
        &mut self,
        estate: &mut EStateData<'mcx>,
        eflags: i32,
    ) -> PgResult<()> {
        for r in self.rels.iter_mut().filter(|r| r.is_foreign()) {
            r.direct = self.plan.fdwDirectModifyPlans.is_member(r.list as i32);
            if !r.direct {
                let routine = r.routine(estate)?;
                let state = (routine.begin)(self.plan, r.rti, r.list, estate, eflags)?;
                r.foreign = Some(Foreign::new(estate, routine, state));
            }
        }
        Ok(())
    }

    /// `ExecInitRoutingInfo` of a foreign partition; `own`: it is one of the plan's relations.
    pub(super) fn begin_routed(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        returning: &NodeList<'mcx>,
        options: &NodeList<'mcx>,
        own: bool,
    ) -> PgResult<()> {
        let routine = self.r(id).routine(estate)?;
        let Some(begin) = routine.begin_insert else {
            return Err(internal("the foreign-data wrapper takes no routed rows"));
        };
        let (rel, root) = (self.rel(id), self.r(RelId::Root).rti);
        // an UPDATE's lists name the columns by its first relation
        let first = match self.plan.operation {
            CmdType::CMD_UPDATE => self.rels[0].rti,
            _ => root,
        };
        let state = begin(
            self.plan, estate, &rel, root, first, returning, options, own,
        )?;
        self.r_mut(id).foreign = Some(Foreign::new(estate, routine, state));
        Ok(())
    }

    /// The plan's lists of RETURNING and of checks for its relation `at`, as `renumber` has them.
    pub(super) fn foreign_lists(
        &self,
        estate: &EStateData<'mcx>,
        at: usize,
        renumber: &super::leaf::Renumber<'_>,
    ) -> PgResult<[NodeList<'mcx>; 2]> {
        let of = |lists: &'mcx NodeList<'mcx>| match lists.is_nil() {
            true => Ok(NodeList::nil()),
            false => renumber.list(estate.es_query_cxt, list_at(lists, at)?, false),
        };
        Ok([
            of(&self.plan.returningLists)?,
            of(&self.plan.withCheckOptionLists)?,
        ])
    }

    /// `ExecForeignInsert`, `ExecForeignUpdate` or `ExecForeignDelete`: whether the server wrote a row. What it returns of
    /// the row is in `slot`.
    pub(super) fn write_foreign(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        command: CmdType,
        slot: ExecSlotId,
        plan: ExecSlotId,
    ) -> PgResult<bool> {
        if command != CmdType::CMD_DELETE {
            self.prepare(estate, id, command, slot)?;
        }
        let r = self.r_mut(id);
        let relid = r.rel.rd_id;
        let Some(Foreign {
            routine,
            state: Some(state),
        }) = r.foreign
        else {
            return Err(internal("a foreign table without its state"));
        };
        let write = match command {
            CmdType::CMD_INSERT => routine.exec_insert,
            CmdType::CMD_UPDATE => routine.exec_update,
            _ => routine.exec_delete,
        };
        let (wrote, waits) = estate.with_foreign_modify(state, |of, estate| {
            let wrote = write(of, estate, slot, plan)?;
            let batch = routine.batch_size.map_or(1, |size| size(of));
            Ok((wrote, !wrote && command == CmdType::CMD_INSERT && batch > 1))
        })?;
        if waits {
            // sent with its batch, whose end is where the triggers after it would run
            estate.register_pending_foreign_insert(state);
            if let Err(e) = self.may_capture(id) {
                estate.defer_foreign_insert_error(state, e);
            }
        }
        if !wrote {
            return Ok(false);
        }
        let mcx = estate.es_query_cxt;
        let slot = estate.slot_mut(slot);
        if slot.base().is_empty() {
            ::exectuples::exec_store_all_null_tuple(slot, mcx);
        }
        slot.base_mut().tts_tableOid = relid;
        Ok(true)
    }

    /// A transition table takes no row of a foreign table.
    fn may_capture(&self, id: RelId) -> PgResult<()> {
        ::trigger::check_foreign_transition_capture(&self.r(id).rel, self.capture.is_some())
    }

    /// The triggers after a row of a foreign table: they are given the row itself, as it has no address.
    pub(super) fn after_foreign(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: Option<&Target<'mcx>>,
        new: Option<ExecSlotId>,
    ) -> PgResult<()> {
        self.may_capture(id)?;
        let event = match (target, new) {
            (None, _) => TRIGGER_EVENT_INSERT,
            (_, Some(_)) => TRIGGER_EVENT_UPDATE,
            (_, None) => TRIGGER_EVENT_DELETE,
        };
        let fires = self.fires(id, |t| match event {
            TRIGGER_EVENT_INSERT => t.trig_insert_after_row,
            TRIGGER_EVENT_UPDATE => t.trig_update_after_row,
            _ => t.trig_delete_after_row,
        });
        if !fires {
            return Ok(());
        }
        let old = match target {
            None => None,
            Some(target) => Some(self.old_foreign(estate, id, target)?),
        };
        if event == TRIGGER_EVENT_UPDATE {
            self.resolve_updated(estate, id)?;
        }
        let (mcx, row) = (estate.es_query_cxt, row_mcx(estate));
        // two slots of one table: the old row is copied out of its own
        let old = match old {
            None => None,
            Some(old) => Some(::exectuples::exec_copy_slot_heap_tuple(
                estate.slot_mut(old),
                mcx,
                row,
            )?),
        };
        let new = match new {
            None => None,
            Some(new) => Some(tuple!(estate, row, new)),
        };
        let r = self.r_mut(id);
        let columns = r.updated.as_ref().filter(|_| event == TRIGGER_EVENT_UPDATE);
        let mut when = ::trigger::TriggerWhenEval {
            mcx,
            cache: &mut r.when,
            modified_cols: columns,
        };
        ::trigger::ExecARRowTriggersFdw(
            mcx,
            &r.rel,
            r.trigdesc.as_ref().expect("it fires one"),
            event,
            old.as_deref(),
            new.as_ref().map(image),
            Some(&mut when),
            columns,
        )
    }

    /// The old row of a write, which the plan carries, in the slot the triggers read.
    pub(super) fn old_foreign(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &Target<'mcx>,
    ) -> PgResult<ExecSlotId> {
        let old = self.trigger_old(estate, id);
        match target {
            Target::Whole(whole) => whole.store(estate, old)?,
            _ => return Err(internal("wholerow is NULL")),
        }
        Ok(old)
    }
}

/// `EndForeignModify`, `EndForeignInsert`.
pub(super) fn end(r: &mut ResultRel<'_>, estate: &mut EStateData<'_>) -> PgResult<()> {
    match r.foreign.take() {
        Some(Foreign {
            routine,
            state: Some(state),
        }) => (routine.end)(estate.take_foreign_modify(state)),
        _ => Ok(()),
    }
}
