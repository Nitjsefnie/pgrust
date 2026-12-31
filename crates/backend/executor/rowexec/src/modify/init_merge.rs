//! `ExecInitMerge`: the actions of a MERGE for each of its relations.

use ::executils::EStateData;
use ::mcx::PgVec;
use ::types_error::PgResult;
use ::types_nodes::nodes_enums::CmdType;
use ::types_nodes::primnodes::MergeAction;
use ::types_nodes::MergeMatchKind;
use ::types_rel::{Relation, RELKIND_PARTITIONED_TABLE};

use super::errors::internal;
use super::init::{action_of, list_at, qual_list};
use super::leaf::Renumber;
use super::project::{build_update, check_plan_output, projection, qual};
use super::state::{table_slot, Action, Actions, Match, ModifyNode, RelId};

impl<'mcx> ModifyNode<'mcx> {
    /// `ExecInitMerge`.
    pub(super) fn init_merge(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()> {
        let (mcx, plan) = (estate.es_query_cxt, self.plan);
        for i in 0..self.rels.len() {
            let (id, at) = (RelId::Plan(i), self.rels[i].list);
            let rel = self.rel(id);
            let (old, new) = (table_slot(estate, &rel), table_slot(estate, &rel));
            let r = self.r_mut(id);
            (r.old, r.new, r.projected) = (Some(old), Some(new), true);
            let mut actions = Actions {
                matched: PgVec::new_in(mcx),
                by_source: PgVec::new_in(mcx),
                by_target: PgVec::new_in(mcx),
                join: qual(estate, list_at(&plan.mergeJoinConditions, at)?)?,
            };
            for action in list_at(&plan.mergeActionLists, at)? {
                let action = action_of(action);
                let list = actions.list(match action.matchKind {
                    MergeMatchKind::MERGE_WHEN_MATCHED => Match::Matched,
                    MergeMatchKind::MERGE_WHEN_NOT_MATCHED_BY_SOURCE => Match::BySource,
                    MergeMatchKind::MERGE_WHEN_NOT_MATCHED_BY_TARGET => Match::ByTarget,
                });
                ::mcx::pgvec_reserve(list, 1)?;
                list.push(self.init_action(estate, &rel, action)?);
            }
            self.r_mut(id).actions = Some(actions);
        }
        let root = self.r(RelId::Root).rel.alias();
        let partitioned = root.rd_rel.relkind == RELKIND_PARTITIONED_TABLE;
        if self.root.is_none() || partitioned || !self.subcommands.insert {
            return Ok(());
        }
        // a table others inherit from takes the new rows itself, by the lists of the first relation
        let first = &self.rels[0];
        let (rti, at) = (first.rti as i32, first.list);
        let map =
            ::tupdesc::build_attrmap_by_name_if_req(mcx, &root.rd_att, &first.rel.rd_att, true)?;
        let renumber = Renumber {
            map: map.as_deref(),
            first: rti,
            row_type: root.rd_rel.reltype,
        };
        self.init_options(estate, RelId::Root, at, &renumber)?;
        self.init_returning(estate, RelId::Root, at, &renumber)
    }

    fn init_action(
        &mut self,
        estate: &mut EStateData<'mcx>,
        rel: &Relation<'mcx>,
        action: &'mcx MergeAction<'mcx>,
    ) -> PgResult<Action<'mcx>> {
        let mut made = Action {
            command: action.commandType,
            when: match action.qual {
                Some(when) => qual(estate, qual_list(when)?)?,
                None => None,
            },
            insert: None,
            update: None,
        };
        let by_source = action.matchKind == MergeMatchKind::MERGE_WHEN_NOT_MATCHED_BY_SOURCE;
        match action.commandType {
            CmdType::CMD_INSERT => {
                let root = self.rel(RelId::Root);
                check_plan_output(&root, &action.targetList)?;
                if root.rd_rel.relkind == RELKIND_PARTITIONED_TABLE {
                    self.init_router(estate)?;
                } else if self.r(RelId::Root).new.is_none() {
                    self.r_mut(RelId::Root).new = Some(table_slot(estate, &root));
                }
                made.insert = projection(estate, &action.targetList, &root, false)?;
                self.subcommands.insert = true;
            }
            CmdType::CMD_UPDATE => {
                let columns = &action.updateColnos;
                made.update = Some(build_update(
                    estate,
                    &action.targetList,
                    true,
                    columns,
                    rel,
                )?);
                self.subcommands.update = true;
                self.subcommands.by_source |= by_source;
            }
            CmdType::CMD_DELETE => {
                self.subcommands.delete = true;
                self.subcommands.by_source |= by_source;
            }
            CmdType::CMD_NOTHING => {}
            _ => return Err(internal("unknown action in MERGE WHEN clause")),
        }
        Ok(made)
    }
}
