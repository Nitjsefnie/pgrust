//! `ExecProcessReturning`.

use ::execexpr::{EvalSlots, RetSlot, RetSlots, SuspendKind};
use ::executils::{EStateData, ExecSlotId};
use ::types_error::PgResult;
use ::types_nodes::nodes_enums::CmdType;
use ::types_slot::{SlotData, TupleSlotKind};

use super::state::{clear, table_slot, two, ModifyNode, RelId};

impl<'mcx> ModifyNode<'mcx> {
    fn null_row(&mut self, estate: &mut EStateData<'mcx>, id: RelId) -> ExecSlotId {
        let mcx = estate.es_query_cxt;
        let r = self.r_mut(id);
        *r.nulls.get_or_insert_with(|| {
            let desc = r.rel.rd_att.clone();
            let slot = estate.exec_init_extra_tuple_slot(Some(desc), TupleSlotKind::Virtual);
            ::exectuples::exec_store_all_null_tuple(estate.slot_mut(slot), mcx);
            slot
        })
    }

    /// `ExecGetReturningSlot`.
    pub(super) fn returning_row(&mut self, estate: &mut EStateData<'mcx>, id: RelId) -> ExecSlotId {
        let r = self.r_mut(id);
        *r.returning_slot
            .get_or_insert_with(|| table_slot(estate, &r.rel))
    }

    /// The deleted row in `from`, which is of `id`, in the root's row type.
    pub(super) fn deleted_to_root(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        from: ExecSlotId,
    ) -> PgResult<ExecSlotId> {
        self.map_to_root(estate, id)?;
        if !matches!(self.r(id).to_root, Some(Some(_))) {
            return Ok(from);
        }
        let to = self.returning_row(estate, RelId::Root);
        let map = self.r(id).to_root.as_ref().and_then(|m| m.as_ref());
        convert(estate, map.expect("seen above"), from, to);
        same_address(estate, from, to);
        Ok(to)
    }

    /// The deleted row in `from`, of the root's row type, in the row type of `id`.
    pub(super) fn deleted_from_root(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        from: ExecSlotId,
    ) -> PgResult<ExecSlotId> {
        self.map_from_root(estate, id)?;
        if !matches!(self.r(id).from_root, Some(Some(_))) {
            return Ok(from);
        }
        let to = self.returning_row(estate, id);
        let map = self.r(id).from_root.as_ref().and_then(|m| m.as_ref());
        convert(estate, map.expect("seen above"), from, to);
        same_address(estate, from, to);
        Ok(to)
    }

    pub(super) fn returns_old(&self, id: RelId) -> bool {
        let state = self.r(id).returning.as_deref();
        state.is_some_and(|s| s.has_old())
    }

    /// The RETURNING row for a row a Foreign Scan has written, which it left in the executor's state.
    pub(super) fn returning_direct(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        plan: ExecSlotId,
    ) -> PgResult<ExecSlotId> {
        let row = estate.es_direct_returning_slot.take();
        let row = row.ok_or_else(|| super::errors::internal("a direct write returned no row"))?;
        estate.slot_mut(row).base_mut().tts_tableOid = self.r(id).rel.rd_id;
        let command = self.plan.operation;
        let (old, new) = match command {
            CmdType::CMD_DELETE => (Some(row), None),
            _ => (None, Some(row)),
        };
        self.returning(estate, id, command, old, new, plan)
    }

    /// The RETURNING row of `id` for a row written: its old and new version where there is one, and the plan's row.
    pub(super) fn returning(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        command: CmdType,
        old: Option<ExecSlotId>,
        new: Option<ExecSlotId>,
        plan: ExecSlotId,
    ) -> PgResult<ExecSlotId> {
        let state = self.r(id).returning.as_deref().expect("a RETURNING list");
        let (has_old, has_new) = (state.has_old(), state.has_new());
        let [old_row, new_row] = [(old, has_old), (new, has_new)].map(|(row, wanted)| match row {
            None if wanted => Some(self.null_row(estate, id)),
            row => row.filter(|_| wanted),
        });
        let row = match command {
            CmdType::CMD_DELETE => old,
            _ => new,
        };
        let row = row.expect("the row written");
        // a row a MERGE moves is inserted by its UPDATE
        let action = self.action.unwrap_or(command);
        let ecxt = self.expr_context(estate);
        let result = self.returning_slot.expect("a RETURNING list");
        // an INSERT may take the plan's row as its own; its RETURNING list names no other column of the plan then
        let outer = Some(plan).filter(|&p| p != row);
        let e = estate.ecxt_mut(ecxt);
        (e.ecxt_scantuple, e.ecxt_innertuple, e.ecxt_outertuple) = (Some(row), None, outer);
        clear(estate, result);
        let state = self.r_mut(id).returning.as_deref_mut();
        let state = state.expect("a RETURNING list");
        state.set_old_new_null(old.is_none(), new.is_none());
        state.set_merge_action(Some(action));
        // SAFETY: the context is boxed in the estate; the row is read before it is reset for the next one.
        unsafe { state.arm_result_mcx_raw(estate.ecxt(ecxt).per_tuple_mcx()) };
        let mut resume = None;
        loop {
            let suspended = {
                let table = Slots::new(estate, [Some(result), Some(row), outer, old_row, new_row]);
                let source = |slot: Option<ExecSlotId>| match slot {
                    None => RetSlot::None,
                    Some(slot) if slot == row => RetSlot::Scan,
                    // SAFETY: `Slots::new` found it apart from the others.
                    Some(slot) => RetSlot::Slot(unsafe { table.get(slot) }),
                };
                let mut sources = RetSlots {
                    old: source(old_row),
                    new: source(new_row),
                };
                // SAFETY: as above.
                let mut slots = EvalSlots {
                    scan: Some(unsafe { table.get(row) }),
                    inner: None,
                    outer: outer.map(|slot| unsafe { table.get(slot) }),
                };
                // SAFETY: as above.
                let to = unsafe { table.get(result) };
                ::execexpr::exec_project_returning_outcome(
                    state,
                    &mut slots,
                    &mut sources,
                    to,
                    resume.take(),
                )?
            };
            let Some(at) = suspended else {
                ::exectuples::exec_store_virtual_tuple(estate.slot_mut(result));
                return Ok(result);
            };
            let value = match at.kind {
                SuspendKind::SubPlan(plan) => ::executils::run_subplan_eval(plan, estate, ecxt)?,
                SuspendKind::ParamExec(param) => {
                    ::executils::exec_set_param_plan(estate, param)?;
                    ::datum::NullableDatum::null()
                }
            };
            resume = Some(at.resume_with(value));
        }
    }
}

/// `execute_attr_map_slot` between two slots of the tuple table.
pub(super) fn convert<'mcx>(
    estate: &mut EStateData<'mcx>,
    map: &[i16],
    from: ExecSlotId,
    to: ExecSlotId,
) {
    let mcx = estate.es_query_cxt;
    let [from, to] = two(estate, from, to);
    ::exectuples::execute_attr_map_slot(map, from, to, mcx);
}

fn same_address(estate: &mut EStateData<'_>, from: ExecSlotId, to: ExecSlotId) {
    let [from, to] = two(estate, from, to);
    let (from, to) = (from.base(), to.base_mut());
    (to.tts_tableOid, to.tts_tid) = (from.tts_tableOid, from.tts_tid);
}

struct Slots<'mcx>(*mut SlotData<'mcx>);

impl<'mcx> Slots<'mcx> {
    /// # Panics
    /// Unless the slots are there, and apart but for the old or the new row being the row itself.
    fn new(estate: &mut EStateData<'mcx>, ids: [Option<ExecSlotId>; 5]) -> Self {
        let table = &mut estate.es_tupleTable[..];
        for (i, id) in ids.iter().enumerate() {
            let Some(id) = id else { continue };
            assert!((id.0 as usize) < table.len(), "no such slot");
            for (j, other) in ids.iter().enumerate().skip(i + 1) {
                assert!(*other != Some(*id) || (i == 1 && j > 2), "one slot twice");
            }
        }
        Slots(table.as_mut_ptr())
    }

    /// # Safety
    /// Each slot is asked for once, and the tuple table is not touched while one is held.
    #[allow(clippy::mut_from_ref)]
    unsafe fn get<'a>(&self, id: ExecSlotId) -> &'a mut SlotData<'mcx> {
        // SAFETY: in bounds, `new` looked.
        unsafe { &mut *self.0.add(id.0 as usize) }
    }
}
