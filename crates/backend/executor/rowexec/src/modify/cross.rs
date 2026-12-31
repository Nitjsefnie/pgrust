//! `ExecCrossPartitionUpdate`: a row whose new version belongs to another partition is deleted from its own and
//! inserted by way of the root.

use ::executils::{EStateData, ExecSlotId};
use ::tableam_vocab::TM_Result;
use ::trigger::TriggerWhenEval;
use ::types_error::PgResult;
use ::types_nodes::nodes_enums::CmdType;
use ::types_trigger::RI_TRIGGER_PK;
use ::types_tuple::itemptr::ItemPointerData;

use super::delete::Deleted;
use super::errors;
use super::returning::convert;
use super::row_triggers::child_to_root;
use super::state::{table_slot, ModifyNode, RelId, Row};

#[derive(Default)]
pub struct Moved {
    pub returning: Option<ExecSlotId>,
    /// The row was inserted elsewhere; not when a trigger kept it out.
    pub inserted: bool,
}

/// Why a row was not moved: its state, for a MERGE, or the new version made again from a newer row.
pub type NotMoved = (TM_Result, Option<ExecSlotId>);

impl<'mcx> ModifyNode<'mcx> {
    /// The root's router and the slot rows go through on their way to it.
    pub(super) fn init_router(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()> {
        if self.router.is_none() {
            let mcx = estate.es_query_cxt;
            let rel = self.rel(RelId::Root);
            let directory = &mut estate.es_partition_directory;
            let router = ::execpartition::PartitionTupleRouting::new(mcx, &rel, directory)?;
            self.router = Some(::mcx::alloc_in(mcx, router)?);
            self.root_slot = Some(table_slot(estate, &rel));
        }
        Ok(())
    }

    pub(super) fn move_row(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        tid: &mut ItemPointerData,
        slot: ExecSlotId,
        row: &mut Row,
    ) -> PgResult<Result<Moved, NotMoved>> {
        row.deleted = None;
        if self.on_conflict_update() {
            return Err(errors::moved_on_conflict());
        }
        if self.is_target(id) {
            return Err(self.misfit(estate, id, slot));
        }
        self.init_router(estate)?;
        match self.delete_moving(estate, id, tid, row)? {
            Deleted::Done => {}
            Deleted::Not(result, newer) => {
                if self.plan.operation == CmdType::CMD_MERGE {
                    return Ok(match result {
                        TM_Result::TM_Ok => Ok(Moved::default()),
                        _ => Err((result, None)),
                    });
                }
                let Some(newer) = newer else {
                    return Ok(Ok(Moved::default()));
                };
                self.init_update(estate, id)?;
                let old = self.r(id).old.expect("projected");
                self.fetch(estate, id, *tid, old, "failed to fetch tuple being updated")?;
                let again = self.updated_row(estate, id, newer, old)?;
                return Ok(Err((result, Some(again))));
            }
        }
        self.map_to_root(estate, id)?;
        let mut to = slot;
        if let Some(Some(map)) = self.r(id).to_root.as_ref() {
            to = self.root_slot.expect("made with the router");
            convert(estate, map, slot, to);
        }
        let inserted = self.insert(estate, RelId::Root, to, row)?;
        if let Some((slot, leaf)) = inserted.row {
            if self.fires(id, |t| t.trig_update_after_row) {
                self.check_ancestors(estate, id)?;
                let new = estate.slot(slot).base().tts_tid;
                self.after_move(estate, (id, *tid), (leaf, new))?;
            }
        }
        Ok(Ok(Moved {
            returning: inserted.returning,
            inserted: inserted.row.is_some(),
        }))
    }

    /// A foreign key that points at a partitioned table between the root and the partition cannot be checked.
    fn check_ancestors(&self, estate: &EStateData<'mcx>, id: RelId) -> PgResult<()> {
        let mcx = estate.es_query_cxt;
        let root = self.rel(RelId::Root);
        let above = ::pg_inherits::get_partition_ancestors(mcx, self.r(id).rel.rd_id)?;
        for &relid in above.iter().take_while(|&&a| a != root.rd_id) {
            let desc = ::relcache_seams::relation_get_trigger_desc::call(relid)?;
            let named = desc.is_some_and(|d| {
                d.trig_update_after_row
                    && d.triggers.iter().any(|t| {
                        !t.tgisclone && ::trigger::ri_trigger_kind(t.tgfoid) == RI_TRIGGER_PK
                    })
            });
            if named {
                let name = ::lsyscache::relation::get_rel_name(mcx, relid)?;
                let name = name.as_ref().map_or("", |n| n.as_str());
                return Err(errors::key_on_ancestor(name, root.name()));
            }
        }
        Ok(())
    }

    /// The root's own AFTER UPDATE triggers for a row that moved from `from` to `to`: they check the foreign keys that
    /// point at the root (ExecCrossPartitionUpdateForeignKey).
    pub(super) fn after_move(
        &mut self,
        estate: &mut EStateData<'mcx>,
        (from, old): (RelId, ItemPointerData),
        (to, new): (RelId, ItemPointerData),
    ) -> PgResult<()> {
        self.map_to_root(estate, from)?;
        self.map_to_root(estate, to)?;
        self.resolve_updated(estate, RelId::Root)?;
        let [source, target, root] = [from, to, RelId::Root].map(|id| self.rel(id));
        let [old_map, new_map] = [from, to].map(|id| self.r_mut(id).to_root.take());
        let old_conv = child_to_root(&old_map, &source, &root);
        let new_conv = child_to_root(&new_map, &target, &root);
        let mcx = estate.es_query_cxt;
        let r = self.r_mut(RelId::Root);
        let columns = r.updated.as_ref();
        let mut when = TriggerWhenEval {
            mcx,
            cache: &mut r.when,
            modified_cols: columns,
        };
        let result = ::trigger::ExecARUpdateTriggers(
            mcx,
            &r.rel,
            r.trigdesc.as_ref(),
            Some(&source),
            Some(&target),
            Some(old),
            Some(new),
            &[],
            None,
            Some(&mut when),
            true,
            old_conv.as_ref(),
            new_conv.as_ref(),
            columns,
        );
        self.r_mut(from).to_root = old_map;
        self.r_mut(to).to_root = new_map;
        result
    }
}
