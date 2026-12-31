//! The partitions rows are routed to (ExecPrepareTupleRouting, ExecInitPartitionInfo).

use ::executils::{EStateData, ExecSlotId};
use ::mcx::PgVec;
use ::types_core::Oid;
use ::types_error::PgResult;
use ::types_nodes::list::{IntList, NodeList};
use ::types_nodes::nodes_enums::CmdType;
use ::types_nodes::primnodes::INNER_VAR;
use ::types_nodes::Node;
use ::types_rel::Relation;

use super::errors;
use super::init::{conflict_set, qual_list};
use super::returning::convert;
use super::state::{row_mcx, table_slot, ModifyNode, RelId, ResultRel};

/// Renumbers the columns of the plan's first relation to a partition's.
pub struct Renumber<'a> {
    pub map: Option<&'a [i16]>,
    pub first: i32,
    pub row_type: Oid,
}

impl Renumber<'_> {
    fn node<'mcx>(
        &self,
        mcx: ::mcx::Mcx<'mcx>,
        node: Node<'mcx>,
        excluded: bool,
    ) -> PgResult<Node<'mcx>> {
        let Some(map) = self.map else {
            return Ok(node);
        };
        let mut node = node;
        for of in [INNER_VAR, self.first]
            .into_iter()
            .skip(usize::from(!excluded))
        {
            node = ::rewrite_manip::map_variable_attnos(mcx, node, of, 0, map, self.row_type)?.0;
        }
        Ok(node)
    }

    /// `map_variable_attnos` over a list, of the EXCLUDED row's columns too if asked.
    pub fn list<'mcx>(
        &self,
        mcx: ::mcx::Mcx<'mcx>,
        list: &NodeList<'mcx>,
        excluded: bool,
    ) -> PgResult<NodeList<'mcx>> {
        let mut out = NodeList::with_capacity(mcx, list.len())?;
        for node in list {
            out.lappend(mcx, self.node(mcx, node, excluded)?)?;
        }
        Ok(out)
    }
}

impl<'mcx> ModifyNode<'mcx> {
    /// Where the row in `slot`, of the root's row type, belongs, and the row in that partition's row type.
    pub(super) fn route(
        &mut self,
        estate: &mut EStateData<'mcx>,
        slot: ExecSlotId,
    ) -> PgResult<(RelId, ExecSlotId)> {
        let memory = row_mcx(estate);
        let router = self.router.as_mut().expect("the target is partitioned");
        let at = router.find_partition(
            &mut estate.es_tupleTable[slot.0 as usize],
            memory,
            &mut estate.es_partition_directory,
            Some(&self.named),
        )?;
        let id = match self.routes.get(at) {
            Some(Some(id)) => *id,
            _ => self.init_leaf(estate, at)?,
        };
        self.map_from_root(estate, id)?;
        if !matches!(self.r(id).from_root, Some(Some(_))) {
            return Ok((id, slot));
        }
        let r = self.r_mut(id);
        let to = *r.routed.get_or_insert_with(|| table_slot(estate, &r.rel));
        let map = r.from_root.as_ref().and_then(|m| m.as_ref());
        convert(estate, map.expect("seen above"), slot, to);
        Ok((id, to))
    }

    /// `ExecFindPartition` on its first row for a partition: the plan's own relation where it is one of them, whose
    /// policies and RETURNING list are its own.
    fn init_leaf(&mut self, estate: &mut EStateData<'mcx>, at: usize) -> PgResult<RelId> {
        let router = self.router.as_ref().expect("the target is partitioned");
        let rel = router.leaf_rel(at).alias();
        let own = self.rels.iter().position(|r| r.rel.rd_id == rel.rd_id);
        let id = match own {
            Some(i) => {
                self.check_target(estate, RelId::Plan(i), CmdType::CMD_INSERT, None)?;
                if self.rels[i].is_foreign() {
                    // the wrapper refuses it: the UPDATE would come to the row again
                    let none = NodeList::nil();
                    self.begin_routed(estate, RelId::Plan(i), &none, &none, true)?;
                }
                RelId::Plan(i)
            }
            None => {
                let mut leaf = ResultRel::new(estate, rel.alias(), 0, true)?;
                leaf.opened = ::trigger::instr::routed(&rel, leaf.trigdesc.as_deref())?;
                ::mcx::pgvec_reserve(&mut self.leaves, 1)?;
                self.leaves.push(leaf);
                let id = RelId::Leaf(self.leaves.len() - 1);
                self.check_target(estate, id, CmdType::CMD_INSERT, None)?;
                self.init_leaf_lists(estate, id, &rel)?;
                id
            }
        };
        while self.routes.len() <= at {
            ::mcx::pgvec_reserve(&mut self.routes, 1)?;
            self.routes.push(None);
        }
        self.routes[at] = Some(id);
        Ok(id)
    }

    /// The plan's lists for its first relation, made for the partition.
    fn init_leaf_lists(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        rel: &Relation<'mcx>,
    ) -> PgResult<()> {
        let (mcx, plan) = (estate.es_query_cxt, self.plan);
        let first = &self.rels[0];
        let (rti, at) = (first.rti as i32, first.list);
        let map =
            ::tupdesc::build_attrmap_by_name_if_req(mcx, &rel.rd_att, &first.rel.rd_att, false)?;
        let renumber = Renumber {
            map: map.as_deref(),
            first: rti,
            row_type: rel.rd_rel.reltype,
        };
        self.init_options(estate, id, at, &renumber)?;
        self.init_returning(estate, id, at, &renumber)?;
        if self.r(id).is_foreign() {
            let [returning, options] = self.foreign_lists(estate, at, &renumber)?;
            self.begin_routed(estate, id, &returning, &options, false)?;
        }
        if plan.onConflictAction == ::types_nodes::OnConflictAction::ONCONFLICT_NONE as u32 {
            return Ok(());
        }
        self.init_leaf_arbiters(estate, id)?;
        if !self.on_conflict_update() {
            return Ok(());
        }
        let set = renumber.list(mcx, &plan.onConflictSet, true)?;
        let mut columns = IntList::with_capacity(mcx, plan.onConflictCols.len())?;
        for column in plan.onConflictCols.iter() {
            let to = map
                .as_ref()
                .map_or(column, |m| i32::from(m[column as usize - 1]));
            columns.lappend(mcx, to)?;
        }
        let only = match plan.onConflictWhere {
            Some(only) => Some(renumber.list(mcx, qual_list(only)?, true)?),
            None => None,
        };
        self.r_mut(id).conflict = Some(conflict_set(estate, rel, &set, &columns, only.as_ref())?);
        Ok(())
    }

    /// A partition judges by its own indexes that belong to those the statement names.
    fn init_leaf_arbiters(&mut self, estate: &EStateData<'mcx>, id: RelId) -> PgResult<()> {
        let mcx = estate.es_query_cxt;
        let mut own = PgVec::new_in(mcx);
        let named = &self.r(RelId::Root).arbiters;
        if named.is_empty() {
            return Ok(());
        }
        let indexes = ::relcache_seams::relation_get_index_list::call(mcx, self.r(id).rel.rd_id)?;
        for &index in indexes.iter() {
            let above = ::pg_inherits::get_partition_ancestors(mcx, index)?;
            for _ in named.iter().filter(|&n| above.contains(n)) {
                ::mcx::pgvec_reserve(&mut own, 1)?;
                own.push(index);
            }
        }
        if own.len() != named.len() {
            return Err(errors::internal("invalid arbiter index list"));
        }
        self.r_mut(id).arbiters = own;
        Ok(())
    }
}
