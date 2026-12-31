//! The triggers FOR EACH ROW: before a write, in its place, and after it (trigger.c).

use std::rc::Rc;

use ::executils::{EStateData, ExecSlotId};
use ::mcx::Mcx;
use ::tableam_vocab::{LockTupleMode, TM_Result};
use ::trigger::{ChildToRoot, TransitionCaptureState, TriggerFmgrCache, TriggerWhenEval};
use ::types_core::Oid;
use ::types_error::PgResult;
use ::types_nodes::nodes_enums::CmdType;
use ::types_rel::Relation;
use ::types_trigger::TriggerDesc;
use ::types_tuple::itemptr::ItemPointerData;

use super::errors;
use super::state::{
    materialize, row_mcx, table_slot, two, ModifyNode, RelId, ResultRel, Row, Target,
};

/// What the triggers before a write leave to do.
pub enum Before {
    Write,
    /// Nothing, or what the caller makes of the row's state: `TM_Ok` where a trigger suppressed the write.
    Stop(TM_Result),
    /// The row had been updated meanwhile and passed the recheck: the plan's row for its newest version.
    Newer(ExecSlotId),
}

/// The parts of a relation its triggers are called with.
fn firing<'a, 'mcx>(
    r: &'a mut ResultRel<'mcx>,
    mcx: Mcx<'mcx>,
) -> (
    &'a Relation<'mcx>,
    &'a Rc<TriggerDesc<'static>>,
    &'a mut TriggerFmgrCache,
    TriggerWhenEval<'a, 'mcx>,
) {
    ::trigger::instr::writer(r.opened);
    let when = TriggerWhenEval {
        mcx,
        cache: &mut r.when,
        modified_cols: r.updated.as_ref(),
    };
    let desc = r.trigdesc.as_ref().expect("the caller saw a trigger");
    (&r.rel, desc, &mut r.fmgr, when)
}

impl<'mcx> ModifyNode<'mcx> {
    pub(super) fn fires(&self, id: RelId, which: impl Fn(&TriggerDesc<'static>) -> bool) -> bool {
        self.r(id).trigdesc.as_deref().is_some_and(which)
    }

    /// `ExecGetTriggerOldSlot`.
    pub(super) fn trigger_old(&mut self, estate: &mut EStateData<'mcx>, id: RelId) -> ExecSlotId {
        let r = self.r_mut(id);
        *r.trigger_old
            .get_or_insert_with(|| table_slot(estate, &r.rel))
    }

    /// `ExecBRInsertTriggers`, or with `instead` `ExecIRInsertTriggers`.
    pub(super) fn insert_triggers(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        slot: ExecSlotId,
        instead: bool,
    ) -> PgResult<bool> {
        let (mcx, row) = (estate.es_query_cxt, row_mcx(estate));
        let (rel, desc, fmgr, mut when) = firing(self.r_mut(id), mcx);
        let fire = match instead {
            true => ::trigger::ExecIRInsertTriggersIn,
            false => ::trigger::ExecBRInsertTriggersIn,
        };
        fire(mcx, row, rel, desc, fmgr, &mut when, estate.slot_mut(slot))
    }

    /// `ExecIRDeleteTriggers`.
    pub(super) fn instead_of_delete(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &Target<'mcx>,
    ) -> PgResult<bool> {
        let old = self.trigger_old(estate, id);
        let Target::Whole(whole) = target else {
            return Err(errors::internal("wholerow is NULL"));
        };
        whole.store(estate, old)?;
        self.fire_delete(estate, id, old, true)
    }

    fn fire_delete(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        old: ExecSlotId,
        instead: bool,
    ) -> PgResult<bool> {
        let (mcx, row) = (estate.es_query_cxt, row_mcx(estate));
        let (rel, desc, fmgr, mut when) = firing(self.r_mut(id), mcx);
        let old = estate.slot_mut(old);
        ::trigger::delete_row_triggers(mcx, row, rel, desc, fmgr, &mut when, old, instead)
    }

    /// `ExecIRUpdateTriggers`.
    pub(super) fn instead_of_update(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &Target<'mcx>,
        new: ExecSlotId,
    ) -> PgResult<bool> {
        let old = self.trigger_old(estate, id);
        let Target::Whole(whole) = target else {
            return Err(errors::internal("wholerow is NULL"));
        };
        whole.store(estate, old)?;
        self.fire_update(estate, id, old, new, true)
    }

    fn fire_update(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        old: ExecSlotId,
        new: ExecSlotId,
        instead: bool,
    ) -> PgResult<bool> {
        let (mcx, row) = (estate.es_query_cxt, row_mcx(estate));
        let r = self.r_mut(id);
        let updated = r.updated.take();
        let (rel, desc, fmgr, mut when) = firing(r, mcx);
        let columns = updated.as_ref().filter(|_| !instead);
        when.modified_cols = columns;
        let [old, new] = two(estate, old, new);
        let result = ::trigger::update_row_triggers(
            mcx, row, rel, desc, fmgr, &mut when, old, new, columns, instead,
        );
        r.updated = updated;
        result
    }

    /// `GetTupleForTrigger` for a write to come: the row locked, in `old`.
    fn lock_for_trigger(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        tid: &mut ItemPointerData,
        old: ExecSlotId,
        mode: LockTupleMode,
        row: &mut Row,
    ) -> PgResult<Before> {
        let fixed = ::xact::IsolationUsesXactSnapshot();
        let (result, tmfd) = self.lock(estate, id, tid, old, mode, !fixed)?;
        row.tmfd = tmfd;
        match result {
            TM_Result::TM_SelfModified if tmfd.cmax != estate.es_output_cid => {
                Err(errors::by_own_trigger("updated"))
            }
            TM_Result::TM_SelfModified => Ok(Before::Stop(result)),
            TM_Result::TM_Ok if !tmfd.traversed => Ok(Before::Write),
            // a MERGE looks for its action anew
            TM_Result::TM_Ok if self.plan.operation == CmdType::CMD_MERGE => {
                Ok(Before::Stop(TM_Result::TM_Updated))
            }
            TM_Result::TM_Ok => Ok(match self.recheck(estate, id, old)? {
                Some(newer) => Before::Newer(newer),
                None => Before::Stop(result),
            }),
            TM_Result::TM_Updated if fixed => Err(errors::concurrent("update")),
            TM_Result::TM_Deleted if fixed => Err(errors::concurrent("delete")),
            TM_Result::TM_Deleted => Ok(Before::Stop(result)),
            TM_Result::TM_Invisible => Err(errors::internal("attempted to lock invisible tuple")),
            _ => Err(errors::status("unexpected table_tuple_lock", result)),
        }
    }

    /// `ExecDeletePrologue`. With `again` the caller wants the newer row for itself and no trigger fired for it.
    pub(super) fn before_delete(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &mut Target<'mcx>,
        row: &mut Row,
        again: bool,
    ) -> PgResult<Before> {
        if !self.fires(id, |t| t.trig_delete_before_row) {
            return Ok(Before::Write);
        }
        estate.flush_pending_foreign_inserts()?;
        if self.r(id).is_foreign() {
            let old = self.old_foreign(estate, id, target)?;
            return Ok(match self.fire_delete(estate, id, old, false)? {
                true => Before::Write,
                false => Before::Stop(TM_Result::TM_Ok),
            });
        }
        let Target::Tid(tid) = target else {
            return Ok(Before::Write);
        };
        let old = self.trigger_old(estate, id);
        let mode = LockTupleMode::LockTupleExclusive;
        match self.lock_for_trigger(estate, id, tid, old, mode, row)? {
            Before::Newer(_) if !again => {}
            Before::Write => {}
            stop => return Ok(stop),
        }
        Ok(match self.fire_delete(estate, id, old, false)? {
            true => Before::Write,
            false => Before::Stop(TM_Result::TM_Ok),
        })
    }

    /// `ExecBRUpdateTriggers`, for the new row in `new`: it is made again where the old one had been updated meanwhile.
    pub(super) fn before_update(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &mut Target<'mcx>,
        new: ExecSlotId,
        row: &mut Row,
    ) -> PgResult<Before> {
        if !self.fires(id, |t| t.trig_update_before_row) {
            return Ok(Before::Write);
        }
        estate.flush_pending_foreign_inserts()?;
        if self.r(id).is_foreign() {
            self.resolve_updated(estate, id)?;
            let old = self.old_foreign(estate, id, target)?;
            return Ok(match self.fire_update(estate, id, old, new, false)? {
                true => Before::Write,
                false => Before::Stop(TM_Result::TM_Ok),
            });
        }
        let Target::Tid(tid) = target else {
            return Ok(Before::Write);
        };
        let mode = self.update_lock(estate, id)?;
        let old = self.trigger_old(estate, id);
        match self.lock_for_trigger(estate, id, tid, old, mode, row)? {
            Before::Write => {}
            Before::Newer(newer) => {
                let made = self.updated_row(estate, id, newer, old)?;
                if made != new {
                    let mcx = estate.es_query_cxt;
                    let [made, new] = two(estate, made, new);
                    ::exectuples::exec_copy_slot(new, made, mcx, mcx)?;
                }
                // it may point into the page only `old` keeps in memory
                materialize(estate, new)?;
            }
            stop => return Ok(stop),
        }
        Ok(match self.fire_update(estate, id, old, new, false)? {
            true => Before::Write,
            false => Before::Stop(TM_Result::TM_Ok),
        })
    }

    /// `ExecARInsertTriggers`, or for a row an UPDATE moves here its place in that command's NEW TABLE, then the
    /// triggers.
    pub(super) fn after_insert(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        slot: ExecSlotId,
        recheck: &[Oid],
    ) -> PgResult<()> {
        if self.r(id).is_foreign() {
            return self.after_foreign(estate, id, None, Some(slot));
        }
        let capture = self.capture.take();
        let fires = self.fires(id, |t| t.trig_insert_after_row);
        let tid = estate.slot(slot).base().tts_tid;
        let result = if capture.is_none() && !fires {
            Ok(())
        } else {
            self.queue_insert(estate, id, tid, recheck, capture.as_ref())
        };
        self.capture = capture;
        result
    }

    fn queue_insert(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        tid: ItemPointerData,
        recheck: &[Oid],
        mut capture: Option<&TransitionCaptureState>,
    ) -> PgResult<()> {
        // a moved row is the UPDATE's, in a MERGE too (PostgreSQL 84b3606)
        if self.moves() {
            if capture.is_some_and(|c| c.tcs_update_new_table) {
                self.capture_moved(estate, id, None, Some(tid), capture)?;
            }
            capture = None;
        }
        self.map_to_root(estate, id)?;
        let root = self.rel(RelId::Root);
        let r = self.r_mut(id);
        let map = r.to_root.take();
        let mcx = estate.es_query_cxt;
        let mut when = TriggerWhenEval {
            mcx,
            cache: &mut r.when,
            modified_cols: None,
        };
        let (rel, desc, when) = (&r.rel, r.trigdesc.as_ref(), Some(&mut when));
        let to_root = child_to_root(&map, rel, &root);
        let to_root = to_root.as_ref();
        let result =
            ::trigger::ExecARInsertTriggers(mcx, rel, desc, tid, recheck, capture, when, to_root);
        r.to_root = map;
        result
    }

    /// One half of a row that moves, for the transition tables of the UPDATE.
    fn capture_moved(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        old: Option<ItemPointerData>,
        new: Option<ItemPointerData>,
        capture: Option<&TransitionCaptureState>,
    ) -> PgResult<()> {
        self.map_to_root(estate, id)?;
        let root = self.rel(RelId::Root);
        let r = self.r(id);
        let to_root = child_to_root(&r.to_root, &r.rel, &root);
        let to_root = to_root.as_ref();
        ::trigger::ExecARUpdateTriggers(
            estate.es_query_cxt,
            &r.rel,
            r.trigdesc.as_ref(),
            None,
            None,
            old,
            new,
            &[],
            capture,
            None,
            false,
            to_root,
            to_root,
            None,
        )
    }

    /// `ExecDeleteEpilogue`: with `moving` the row goes to another partition.
    pub(super) fn after_delete(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &Target<'mcx>,
        moving: bool,
    ) -> PgResult<()> {
        if self.r(id).is_foreign() {
            return self.after_foreign(estate, id, Some(target), None);
        }
        let (Target::Tid(tid), fires) = (*target, self.fires(id, |t| t.trig_delete_after_row))
        else {
            return Ok(());
        };
        let capture = self.capture.take();
        let result = if capture.is_none() && !fires {
            Ok(())
        } else {
            self.queue_delete(estate, id, tid, moving, capture.as_ref())
        };
        self.capture = capture;
        result
    }

    fn queue_delete(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        tid: ItemPointerData,
        moving: bool,
        mut capture: Option<&TransitionCaptureState>,
    ) -> PgResult<()> {
        if moving && self.moves() {
            if capture.is_some_and(|c| c.tcs_update_old_table) {
                self.capture_moved(estate, id, Some(tid), None, capture)?;
            }
            capture = None;
        }
        self.map_to_root(estate, id)?;
        let root = self.rel(RelId::Root);
        let r = self.r_mut(id);
        let map = r.to_root.take();
        let mcx = estate.es_query_cxt;
        let mut when = TriggerWhenEval {
            mcx,
            cache: &mut r.when,
            modified_cols: None,
        };
        let (rel, desc, when) = (&r.rel, r.trigdesc.as_ref(), Some(&mut when));
        let to_root = child_to_root(&map, rel, &root);
        let to_root = to_root.as_ref();
        let result =
            ::trigger::ExecARDeleteTriggers(mcx, rel, desc, tid, capture, when, moving, to_root);
        r.to_root = map;
        result
    }

    /// `ExecARUpdateTriggers` of a row updated in its place.
    pub(super) fn after_update(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &Target<'mcx>,
        slot: ExecSlotId,
        recheck: &[Oid],
    ) -> PgResult<()> {
        if self.r(id).is_foreign() {
            return self.after_foreign(estate, id, Some(target), Some(slot));
        }
        let conflict = self.plan.operation == CmdType::CMD_INSERT;
        let capture = match conflict {
            true => &self.conflict_capture,
            false => &self.capture,
        };
        let (Target::Tid(old), fires) = (*target, self.fires(id, |t| t.trig_update_after_row))
        else {
            return Ok(());
        };
        if capture.is_none() && !fires {
            return Ok(());
        }
        self.map_to_root(estate, id)?;
        self.resolve_updated(estate, id)?;
        let root = self.rel(RelId::Root);
        let capture = match conflict {
            true => self.conflict_capture.take(),
            false => self.capture.take(),
        };
        let new = estate.slot(slot).base().tts_tid;
        let r = self.r_mut(id);
        let map = r.to_root.take();
        let mcx = estate.es_query_cxt;
        let columns = r.updated.as_ref();
        let mut when = TriggerWhenEval {
            mcx,
            cache: &mut r.when,
            modified_cols: columns,
        };
        let to_root = child_to_root(&map, &r.rel, &root);
        let to_root = to_root.as_ref();
        let result = ::trigger::ExecARUpdateTriggers(
            mcx,
            &r.rel,
            r.trigdesc.as_ref(),
            None,
            None,
            Some(old),
            Some(new),
            recheck,
            capture.as_ref(),
            Some(&mut when),
            false,
            to_root,
            to_root,
            columns,
        );
        r.to_root = map;
        match conflict {
            true => self.conflict_capture = capture,
            false => self.capture = capture,
        }
        result
    }
}

/// The conversion of a row of `child` for the root's transition tables and triggers, where their row types differ.
pub(super) fn child_to_root<'a, 'mcx, M: core::ops::Deref<Target = [i16]>>(
    map: &'a Option<Option<M>>,
    child: &'a Relation<'mcx>,
    root: &'a Relation<'mcx>,
) -> Option<ChildToRoot<'a, 'mcx>> {
    let map = map.as_ref()?.as_deref()?;
    Some(ChildToRoot {
        map,
        child_desc: &child.rd_att,
        root_desc: &root.rd_att,
    })
}
