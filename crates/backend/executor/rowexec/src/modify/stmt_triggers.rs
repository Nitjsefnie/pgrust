//! The triggers FOR EACH STATEMENT, which are the target's own (fireBSTriggers, fireASTriggers).

use ::executils::EStateData;
use ::types_error::PgResult;
use ::types_nodes::nodes_enums::CmdType;
use ::types_trigger::*;
use ::types_trigger_call::TriggerData;

use super::state::{row_mcx, ModifyNode, RelId};

impl<'mcx> ModifyNode<'mcx> {
    /// The commands whose triggers the statement fires, in the order of those before it.
    fn commands(&self) -> [Option<CmdType>; 3] {
        use CmdType::*;
        let sub = self.subcommands;
        match self.plan.operation {
            CMD_INSERT => [
                Some(CMD_INSERT),
                self.on_conflict_update().then_some(CMD_UPDATE),
                None,
            ],
            CMD_MERGE => [
                sub.insert.then_some(CMD_INSERT),
                sub.update.then_some(CMD_UPDATE),
                sub.delete.then_some(CMD_DELETE),
            ],
            command => [Some(command), None, None],
        }
    }

    pub(super) fn before_statement(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()> {
        for command in self.commands().into_iter().flatten() {
            self.fire_before(estate, command)?;
        }
        Ok(())
    }

    /// `ExecBSInsertTriggers`, `ExecBSUpdateTriggers`, `ExecBSDeleteTriggers`.
    fn fire_before(&mut self, estate: &mut EStateData<'mcx>, command: CmdType) -> PgResult<()> {
        let Some(desc) = self.r(RelId::Root).trigdesc.clone() else {
            return Ok(());
        };
        let (any, bit, event) = match command {
            CmdType::CMD_INSERT => (
                desc.trig_insert_before_statement,
                TRIGGER_TYPE_INSERT,
                TRIGGER_EVENT_INSERT,
            ),
            CmdType::CMD_UPDATE => (
                desc.trig_update_before_statement,
                TRIGGER_TYPE_UPDATE,
                TRIGGER_EVENT_UPDATE,
            ),
            _ => (
                desc.trig_delete_before_statement,
                TRIGGER_TYPE_DELETE,
                TRIGGER_EVENT_DELETE,
            ),
        };
        let relid = self.r(RelId::Root).rel.rd_id;
        if !any || ::trigger::before_stmt_triggers_fired(relid, event)? {
            return Ok(());
        }
        let update = command == CmdType::CMD_UPDATE;
        if update {
            self.resolve_updated(estate, RelId::Root)?;
        }
        let (mcx, row) = (estate.es_query_cxt, row_mcx(estate));
        let r = self.r_mut(RelId::Root);
        ::trigger::instr::writer(r.opened);
        let updated = r.updated.as_ref().filter(|_| update);
        let mut when = ::trigger::TriggerWhenEval {
            mcx,
            cache: &mut r.when,
            modified_cols: updated,
        };
        let wanted = TRIGGER_TYPE_STATEMENT | TRIGGER_TYPE_BEFORE | bit;
        let event = event | TRIGGER_EVENT_BEFORE;
        for (i, trigger) in desc.triggers.iter().enumerate() {
            if trigger.tgtype & (TRIGGER_TYPE_LEVEL_MASK | TRIGGER_TYPE_TIMING_MASK | bit) != wanted
                || !::trigger::TriggerEnabled(trigger)
                || !when.check(i, trigger, &r.rel, event, None, None)?
            {
                continue;
            }
            let mut data = TriggerData::new(event, &r.rel, None, None, trigger);
            data.tg_updatedcols = updated.map_or(0, |b| core::ptr::from_ref(b) as usize);
            let function = r.fmgr.get(i, trigger.tgfoid)?;
            if ::trigger::ExecCallTriggerFunc(row, &mut data, function, None)?.is_some() {
                return Err(super::errors::statement_trigger_value());
            }
        }
        Ok(())
    }

    /// `fireASTriggers`: they are queued, last command first.
    pub(super) fn after_statement(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()> {
        let Some(desc) = self.r(RelId::Root).trigdesc.clone() else {
            return Ok(());
        };
        let mcx = estate.es_query_cxt;
        for command in self.commands().into_iter().rev().flatten() {
            let update = command == CmdType::CMD_UPDATE;
            if update && desc.trig_update_after_statement {
                self.resolve_updated(estate, RelId::Root)?;
            }
            let conflict = update && self.plan.operation == CmdType::CMD_INSERT;
            let capture = match conflict {
                true => self.conflict_capture.take(),
                false => self.capture.take(),
            };
            let r = self.r_mut(RelId::Root);
            let updated = r.updated.as_ref();
            let mut when = ::trigger::TriggerWhenEval {
                mcx,
                cache: &mut r.when,
                modified_cols: updated,
            };
            let (rel, tables, when) = (&r.rel, capture.as_ref(), Some(&mut when));
            match command {
                CmdType::CMD_INSERT => {
                    ::trigger::ExecASInsertTriggers(rel, &desc, tables, when)?;
                }
                CmdType::CMD_UPDATE => {
                    ::trigger::ExecASUpdateTriggers(rel, &desc, tables, when, updated)?;
                }
                _ => ::trigger::ExecASDeleteTriggers(rel, &desc, tables, when)?,
            }
            match conflict {
                true => self.conflict_capture = capture,
                false => self.capture = capture,
            }
        }
        Ok(())
    }
}
