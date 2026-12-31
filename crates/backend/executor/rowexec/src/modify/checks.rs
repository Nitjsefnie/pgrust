//! What a new row must pass: generated columns first, then the policies and views it is written through, its
//! constraints and its partition's bounds.

use ::executils::{EStateData, ExecSlotId};
use ::mcx::PgVec;
use ::types_error::{PgError, PgResult};
use ::types_nodes::nodes_enums::CmdType;
use ::types_nodes::parsenodes::WCOKind;

use super::errors;
use super::state::{row_mcx, ModifyNode, RelId};

impl<'mcx> ModifyNode<'mcx> {
    /// `ExecWithCheckOptions`: the checks of one kind on the row in `slot`.
    pub(super) fn check_options(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        kind: WCOKind,
        slot: ExecSlotId,
    ) -> PgResult<()> {
        if !self.r(id).options.iter().any(|c| c.kind == kind) {
            return Ok(());
        }
        let mcx = estate.es_query_cxt;
        let ecxt = estate.get_per_tuple_expr_context();
        let e = estate.ecxt_mut(ecxt);
        (e.ecxt_scantuple, e.ecxt_innertuple, e.ecxt_outertuple) = (Some(slot), None, None);
        let options = &mut self.r_mut(id).options;
        let mut options = core::mem::replace(options, PgVec::new_in(mcx));
        let mut result = Ok(());
        for check in options.iter_mut().filter(|c| c.kind == kind) {
            let qual = check.qual.as_deref_mut();
            if ::executils::exec_qual_with_subplans(qual, estate, ecxt)? {
                continue;
            }
            result = Err(if kind == WCOKind::WCO_VIEW_CHECK {
                let (rel, root) = (self.rel(id), self.root_of(id));
                ::nodemodifytable::view_wco_violation(
                    mcx,
                    check.relname,
                    &rel,
                    estate.slot_mut(slot),
                    root.as_ref(),
                    Some(&self.named),
                )
            } else {
                errors::check_option(check)
            });
            break;
        }
        self.r_mut(id).options = options;
        result
    }

    /// `ri_RootResultRelInfo`'s relation.
    pub(super) fn root_of(&self, id: RelId) -> Option<::types_rel::Relation<'mcx>> {
        self.r(id).child.then(|| self.rel(RelId::Root))
    }

    /// The table's id in the row, which constraints and expressions may read, and its stored generated columns.
    pub(super) fn prepare(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        command: CmdType,
        slot: ExecSlotId,
    ) -> PgResult<()> {
        let rel = self.rel(id);
        estate.slot_mut(slot).base_mut().tts_tableOid = rel.rd_id;
        let constr = rel.rd_att.constr.as_deref();
        if !constr.is_some_and(|c| c.has_generated_stored) {
            return Ok(());
        }
        let update = command == CmdType::CMD_UPDATE;
        let r = self.r(id);
        let before = r
            .trigdesc
            .as_ref()
            .is_some_and(|t| t.trig_update_before_row);
        // only those that depend on a column the statement sets, unless a trigger may set any
        let only = match update && !before && r.generated_update.is_none() {
            true => Some(self.set_columns(estate, id)?),
            false => None,
        };
        let row = row_mcx(estate);
        let r = self.r_mut(id);
        let states = match update {
            true => &mut r.generated_update,
            false => &mut r.generated,
        };
        ::nodemodifytable::exec_compute_stored_generated_in(
            estate.es_query_cxt,
            row,
            states,
            only.as_ref(),
            &rel,
            estate.slot_mut(slot),
        )?;
        estate.slot_mut(slot).base_mut().tts_tableOid = rel.rd_id;
        Ok(())
    }

    /// `ExecConstraints`.
    pub(super) fn constraints(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        slot: ExecSlotId,
    ) -> PgResult<()> {
        let (rel, root) = (self.rel(id), self.root_of(id));
        if rel.rd_att.constr.is_none() {
            return Ok(());
        }
        let (mcx, row) = (estate.es_query_cxt, row_mcx(estate));
        let r = self.r_mut(id);
        let (mut checks, mut not_null) = (r.checks.take(), r.virtual_nn.take());
        let result = ::nodemodifytable::exec_constraints_in_row(
            mcx,
            row,
            &mut checks,
            &mut not_null,
            &rel,
            estate.slot_mut(slot),
            root.as_ref(),
            Some(&self.named),
        );
        let r = self.r_mut(id);
        (r.checks, r.virtual_nn) = (checks, not_null);
        result
    }

    /// `ExecPartitionCheck`.
    pub(super) fn fits_partition(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        slot: ExecSlotId,
    ) -> PgResult<bool> {
        let (rel, mcx, row) = (self.rel(id), estate.es_query_cxt, row_mcx(estate));
        let state = &mut self.r_mut(id).partition_check;
        ::execpartition::exec_partition_check_in(mcx, row, state, &rel, estate.slot_mut(slot))
    }

    /// `ExecPartitionCheckEmitError`.
    pub(super) fn misfit(
        &self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        slot: ExecSlotId,
    ) -> Box<PgError> {
        ::execpartition::partition_constraint_violation(
            estate.es_query_cxt,
            &self.rel(id),
            estate.slot_mut(slot),
            Some(&self.named),
            self.root_of(id).as_ref(),
        )
    }
}
