//! `ExecMerge`: the first action of a MERGE whose condition holds, for one row of the join.

use ::executils::{EStateData, EcxtId, ExecSlotId};
use ::tableam_vocab::{TM_Result, TU_UpdateIndexes};
use ::types_error::PgResult;
use ::types_nodes::nodes_enums::CmdType;
use ::types_nodes::parsenodes::WCOKind;
use ::types_slot::TupleSlotKind;
use ::types_tuple::itemptr::ItemPointerData;

use super::errors;
use super::row_triggers::Before;
use super::state::{clear, interrupts, Action, Match, ModifyNode, RelId, Row, Target};
use super::update::Acted;

/// Where the search among the actions for an existing row stands after one was tried.
enum Next {
    /// Done with the row; its RETURNING row.
    Done(Option<ExecSlotId>),
    /// The row is gone, but the source's row is still there.
    NotMatched,
    /// It was updated meanwhile: search again in this list.
    Again(Match),
}

/// What an action did.
enum Did {
    Wrote(TM_Result),
    /// It is over, without the last steps: suppressed by a trigger, or moved to another partition.
    Over(Option<ExecSlotId>),
}

impl<'mcx> ModifyNode<'mcx> {
    /// `target` is `None` for a row of the source nothing in the target joins.
    pub(super) fn merge(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: Option<Target<'mcx>>,
        row: &mut Row,
    ) -> PgResult<Option<ExecSlotId>> {
        if let Some(mut target) = target {
            let plan = row.plan;
            let mut locked = None;
            let (returning, matched) =
                self.merge_matched(estate, id, &mut target, row, &mut locked)?;
            if let Some(tid) = locked {
                self.guard(id, tid, false)?;
            }
            row.plan = plan;
            if matched {
                return Ok(returning);
            }
            if returning.is_some() {
                // one row at a time: the source's own action follows on the next call
                self.pending = Some(plan);
                return Ok(returning);
            }
        }
        self.merge_not_matched(estate, row)
    }

    /// `ExecMergeMatched`: the RETURNING row, and whether the row of the source is done with.
    fn merge_matched(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &mut Target<'mcx>,
        row: &mut Row,
        locked: &mut Option<ItemPointerData>,
    ) -> PgResult<(Option<ExecSlotId>, bool)> {
        let actions = self.r_mut(id).actions.as_mut().expect("a MERGE");
        if actions.matched.is_empty() && actions.by_source.is_empty() {
            return Ok((None, true));
        }
        let old = self.r(id).old.expect("a MERGE");
        let ecxt = self.expr_context(estate);
        let e = estate.ecxt_mut(ecxt);
        (e.ecxt_scantuple, e.ecxt_innertuple, e.ecxt_outertuple) =
            (Some(old), Some(row.plan), None);
        match target {
            Target::Whole(whole) => whole.store(estate, old)?,
            Target::Tid(tid) => {
                if self.r(id).tuple_lock {
                    self.guard(id, *tid, true)?;
                    *locked = Some(*tid);
                }
                self.fetch(estate, id, *tid, old, "failed to fetch the target tuple")?;
            }
            Target::Absent => return Err(super::errors::internal("wholerow is NULL")),
        }
        let mut matched = true;
        let mut list = match self.joins(estate, id, ecxt)? {
            true => Match::Matched,
            false => Match::BySource,
        };
        loop {
            let Some((at, command)) = self.choose(estate, id, list, ecxt)? else {
                return Ok((None, matched));
            };
            let next = self.merge_action(estate, id, target, row, locked, (list, at, command))?;
            match next {
                Next::Done(returning) => return Ok((returning, matched)),
                Next::NotMatched => return Ok((None, false)),
                Next::Again(other) => {
                    matched &= other == list;
                    list = other;
                }
            }
            interrupts()?;
        }
    }

    /// The join condition holds for the row in `old`.
    fn joins(&mut self, estate: &mut EStateData<'mcx>, id: RelId, ecxt: EcxtId) -> PgResult<bool> {
        let actions = self.r_mut(id).actions.as_mut().expect("a MERGE");
        ::executils::exec_qual_with_subplans(actions.join.as_deref_mut(), estate, ecxt)
    }

    /// The first action of the list whose condition holds.
    fn choose(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        list: Match,
        ecxt: EcxtId,
    ) -> PgResult<Option<(usize, CmdType)>> {
        let actions = self.r_mut(id).actions.as_mut().expect("a MERGE");
        for (i, action) in actions.list(list).iter_mut().enumerate() {
            if ::executils::exec_qual_with_subplans(action.when.as_deref_mut(), estate, ecxt)? {
                return Ok(Some((i, action.command)));
            }
        }
        Ok(None)
    }

    fn action_at(&mut self, id: RelId, list: Match, at: usize) -> &mut Action<'mcx> {
        let actions = self.r_mut(id).actions.as_mut().expect("a MERGE");
        &mut actions.list(list)[at]
    }

    fn merge_action(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &mut Target<'mcx>,
        row: &mut Row,
        locked: &mut Option<ItemPointerData>,
        (list, at, command): (Match, usize, CmdType),
    ) -> PgResult<Next> {
        let old = self.r(id).old.expect("a MERGE");
        self.action = Some(command);
        let did = match command {
            CmdType::CMD_UPDATE => {
                self.check_options(estate, id, WCOKind::WCO_RLS_MERGE_UPDATE_CHECK, old)?;
                self.merge_update(estate, id, target, row, (list, at))?
            }
            CmdType::CMD_DELETE => {
                self.check_options(estate, id, WCOKind::WCO_RLS_MERGE_DELETE_CHECK, old)?;
                self.merge_delete(estate, id, target, row)?
            }
            CmdType::CMD_NOTHING => return Ok(Next::Done(None)),
            _ => return Err(errors::internal("unknown action in MERGE WHEN clause")),
        };
        let result = match did {
            Did::Over(returning) => return Ok(Next::Done(returning)),
            Did::Wrote(result) => result,
        };
        let fixed = ::xact::IsolationUsesXactSnapshot();
        match result {
            TM_Result::TM_Ok => {}
            TM_Result::TM_SelfModified => {
                return Err(errors::merge_self_modified(&row.tmfd, estate.es_output_cid))
            }
            TM_Result::TM_Deleted if fixed => return Err(errors::concurrent("delete")),
            TM_Result::TM_Deleted => return Ok(gone(list)),
            TM_Result::TM_Updated if fixed => return Err(errors::concurrent("update")),
            TM_Result::TM_Updated => {
                return self.merge_again(estate, id, target, row, locked, list)
            }
            _ => return Err(errors::status("unexpected tuple operation", result)),
        }
        self.count(estate);
        if self.r(id).returning.is_none() {
            return Ok(Next::Done(None));
        }
        let new = self.r(id).new.filter(|_| command == CmdType::CMD_UPDATE);
        self.returning(estate, id, command, Some(old), new, row.plan)
            .map(|r| Next::Done(Some(r)))
    }

    fn merge_update(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &mut Target<'mcx>,
        row: &mut Row,
        (list, at): (Match, usize),
    ) -> PgResult<Did> {
        let r = self.r(id);
        let (old, new) = (r.old.expect("a MERGE"), r.new.expect("a MERGE"));
        let ecxt = self.expr_context(estate);
        let set = self.action_at(id, list, at).update.as_mut();
        super::project::update(estate, set.expect("an UPDATE"), ecxt, old, old, new)?;
        if let Before::Stop(result) = self.prologue(estate, id, target, new, row)? {
            return Ok(match result {
                TM_Result::TM_Ok => Did::Over(None),
                _ => Did::Wrote(result),
            });
        }
        let mut indexes = TU_UpdateIndexes::TU_None;
        if self.fires(id, |t| t.trig_update_instead_row) {
            if !self.instead_of_update(estate, id, target, new)? {
                return Ok(Did::Over(None));
            }
        } else {
            let mut tid = target.tid();
            let acted = self.act(estate, id, &mut tid, new, row)?;
            *target = Target::Tid(tid);
            match acted {
                Acted::Updated(which) => indexes = which,
                Acted::Moved(moved) => {
                    self.merged.updated += f64::from(u8::from(moved.inserted));
                    return Ok(Did::Over(moved.returning));
                }
                Acted::Failed(result, _) => return Ok(Did::Wrote(result)),
            }
        }
        self.epilogue(estate, id, target, new, indexes)?;
        self.merged.updated += 1.0;
        Ok(Did::Wrote(TM_Result::TM_Ok))
    }

    fn merge_delete(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &mut Target<'mcx>,
        row: &mut Row,
    ) -> PgResult<Did> {
        if let Before::Stop(result) = self.before_delete(estate, id, target, row, false)? {
            return Ok(match result {
                TM_Result::TM_Ok => Did::Over(None),
                _ => Did::Wrote(result),
            });
        }
        if self.fires(id, |t| t.trig_delete_instead_row) {
            if !self.instead_of_delete(estate, id, target)? {
                return Ok(Did::Over(None));
            }
        } else {
            let result = self.delete_tuple(estate, id, target.tid(), row, false)?;
            if result != TM_Result::TM_Ok {
                return Ok(Did::Wrote(result));
            }
        }
        self.after_delete(estate, id, target, false)?;
        self.merged.deleted += 1.0;
        Ok(Did::Wrote(TM_Result::TM_Ok))
    }

    /// The row was updated meanwhile: its newest version is locked, and the join looked at again for it.
    fn merge_again(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        target: &mut Target<'mcx>,
        row: &mut Row,
        locked: &mut Option<ItemPointerData>,
        list: Match,
    ) -> PgResult<Next> {
        let old = self.r(id).old.expect("a MERGE");
        let mode = self.update_lock(estate, id)?;
        let was_matched = list == Match::Matched;
        let slot = match was_matched {
            true => self.recheck_slot(estate, id),
            false => old,
        };
        let mut tid = target.tid();
        let (result, tmfd) = self.lock(estate, id, &mut tid, slot, mode, true)?;
        row.tmfd = tmfd;
        match result {
            TM_Result::TM_Ok => *target = Target::Tid(tid),
            TM_Result::TM_Deleted => return Ok(gone(list)),
            TM_Result::TM_SelfModified => {
                return Err(errors::merge_self_modified(&tmfd, estate.es_output_cid))
            }
            _ => return Err(errors::status("unexpected table_tuple_lock", result)),
        }
        if !was_matched {
            return Ok(Next::Again(list));
        }
        let Some(newer) = self.recheck(estate, id, slot)? else {
            return Ok(Next::Done(None));
        };
        let mut null = false;
        let column = i32::from(self.r(id).rowid);
        ::exectuples::slot_getattr(estate.slot_mut(newer), column, &mut null);
        if self.r(id).tuple_lock {
            if let Some(before) = locked.replace(tid) {
                self.guard(id, before, false)?;
            }
            self.guard(id, tid, true)?;
        }
        self.fetch(estate, id, tid, old, "failed to fetch the target tuple")?;
        let ecxt = self.expr_context(estate);
        if !null && self.joins(estate, id, ecxt)? {
            return Ok(Next::Again(Match::Matched));
        }
        // from here on the source has no row, and RETURNING shows nulls for it
        let plan = row.plan;
        let none = *self.no_source.get_or_insert_with(|| {
            let desc = estate.slot(plan).base().tts_tupleDescriptor.clone();
            estate.exec_init_extra_tuple_slot(desc, TupleSlotKind::Virtual)
        });
        clear(estate, none);
        let mcx = estate.es_query_cxt;
        ::exectuples::exec_store_all_null_tuple(estate.slot_mut(none), mcx);
        row.plan = none;
        estate.ecxt_mut(ecxt).ecxt_innertuple = Some(none);
        // a full join would have given two rows, and EXPLAIN ANALYZE counts them
        if self.subcommands.insert && self.subcommands.by_source {
            if let Some(i) = self.subplan.instr_idx() {
                let of = &mut estate.es_instrumentation[i as usize];
                of.tuplecount += 1.0;
            }
        }
        Ok(Next::Again(Match::BySource))
    }

    /// `ExecMergeNotMatched`: the actions for a row only the source has.
    pub(super) fn merge_not_matched(
        &mut self,
        estate: &mut EStateData<'mcx>,
        row: &mut Row,
    ) -> PgResult<Option<ExecSlotId>> {
        let first = RelId::Plan(0);
        let ecxt = self.expr_context(estate);
        let e = estate.ecxt_mut(ecxt);
        (e.ecxt_scantuple, e.ecxt_innertuple, e.ecxt_outertuple) = (None, Some(row.plan), None);
        let Some((at, command)) = self.choose(estate, first, Match::ByTarget, ecxt)? else {
            return Ok(None);
        };
        self.action = Some(command);
        match command {
            CmdType::CMD_NOTHING => return Ok(None),
            CmdType::CMD_INSERT => {}
            _ => {
                return Err(errors::internal(
                    "unknown action in MERGE WHEN NOT MATCHED clause",
                ))
            }
        }
        let new = match self.router.is_some() {
            true => self.root_slot,
            false => self.r(RelId::Root).new,
        };
        let new = new.expect("made for the INSERT action");
        let list = self.action_at(first, Match::ByTarget, at);
        let list = list.insert.as_deref_mut().expect("an INSERT");
        ::executils::exec_project_with_subplans(list, estate, ecxt, new)?;
        let inserted = self.insert(estate, RelId::Root, new, row)?;
        self.merged.inserted += f64::from(u8::from(inserted.row.is_some()));
        Ok(inserted.returning)
    }
}

/// The target's row was deleted meanwhile: a matched one leaves the source's.
fn gone(list: Match) -> Next {
    match list {
        Match::Matched => Next::NotMatched,
        _ => Next::Done(None),
    }
}
