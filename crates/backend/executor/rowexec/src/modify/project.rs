//! The new row of an INSERT, an UPDATE and a MERGE action (ExecInitInsertProjection, ExecBuildUpdateProjection).

use ::datum::Datum;
use ::executils::{EStateData, EcxtId, ExecSlotId};
use ::mcx::PgVec;
use ::types_error::PgResult;
use ::types_nodes::list::{IntList, NodeList};
use ::types_rel::Relation;
use ::types_slot::TupleSlotKind;

use super::errors::{internal, plan_mismatch, Raise};
use super::state::{clear, table_slot, two, ModifyNode, RelId, State};

#[derive(Clone, Copy)]
enum From {
    Set(u16),
    Old,
    Dropped,
}

/// `ExecBuildUpdateProjection`: each column from the values set or from the old row. The values are the plan's columns,
/// or, with `set`, expressions evaluated first, into a slot of their own.
pub struct UpdateProjection<'mcx> {
    set: Option<(State<'mcx>, ExecSlotId)>,
    columns: PgVec<'mcx, From>,
}

/// `ExecCheckPlanOutput`: `list` makes a row of `rel`.
pub fn check_plan_output<'mcx>(rel: &Relation<'mcx>, list: &NodeList<'mcx>) -> PgResult<()> {
    let desc = &rel.rd_att;
    let mut n = 0;
    for entry in list {
        let entry = entry.as_target_entry().expect("a target list");
        if n >= desc.natts as usize {
            return Err(plan_mismatch("Query has too many columns."));
        }
        let column = desc.attr(n);
        n += 1;
        if column.attisdropped || column.attgenerated != 0 {
            // the planner put a NULL there, of whatever type
            if !entry.expr.as_const().is_some_and(|c| c.constisnull) {
                let what = if column.attisdropped {
                    "dropped"
                } else {
                    "generated"
                };
                return Err(plan_mismatch(format!(
                    "Query provides a value for a {what} column at ordinal position {n}."
                )));
            }
        } else {
            same_type(column.atttypid, n, entry.expr)?;
        }
    }
    if n != desc.natts as usize {
        return Err(plan_mismatch("Query has too few columns."));
    }
    Ok(())
}

fn same_type(column: u32, at: usize, expr: ::types_nodes::Node<'_>) -> PgResult<()> {
    let given = ::execexpr::expr_type(expr);
    if given == column {
        return Ok(());
    }
    let [column, given] =
        [column, given].map(|t| ::format_type::format_type_be(t).unwrap_or_else(|_| "???".into()));
    Err(plan_mismatch(format!(
        "Table has type {column} at ordinal position {at}, but query expects {given}."
    )))
}

pub fn build_update<'mcx>(
    estate: &mut EStateData<'mcx>,
    list: &NodeList<'mcx>,
    evaluate: bool,
    targets: &IntList<'mcx>,
    rel: &Relation<'mcx>,
) -> PgResult<UpdateProjection<'mcx>> {
    let mcx = estate.es_query_cxt;
    let desc = &rel.rd_att;
    let mut columns = PgVec::new_in(mcx);
    columns.extend(
        (0..desc.natts as usize).map(|i| match desc.attr(i).attisdropped {
            true => From::Dropped,
            false => From::Old,
        }),
    );
    let mut entries = list
        .iter()
        .map(|e| e.as_target_entry().expect("a target list"));
    for (i, target) in targets.iter().enumerate() {
        let Some(entry) = entries.next().filter(|e| !e.resjunk) else {
            return Err(internal("targetColnos does not match subplan target list"));
        };
        if target <= 0 || target > desc.natts {
            return Err(plan_mismatch("Query has too many columns."));
        }
        let column = desc.attr(target as usize - 1);
        if column.attisdropped {
            return Err(plan_mismatch(format!(
                "Query provides a value for a dropped column at ordinal position {target}."
            )));
        }
        same_type(column.atttypid, target as usize, entry.expr)?;
        columns[target as usize - 1] = From::Set(i as u16);
    }
    if entries.any(|e| !e.resjunk) {
        return Err(internal("targetColnos does not match subplan target list"));
    }
    let set = if evaluate {
        let set = projection(estate, list, rel, false)?;
        let desc = ::execscan::exec_type_from_tl(mcx, list)?;
        let slot = estate.exec_init_extra_tuple_slot(Some(desc), TupleSlotKind::Virtual);
        Some((set, slot))
    } else {
        None
    };
    Ok(UpdateProjection { set, columns })
}

/// `ExecBuildProjectionInfo` over rows of `rel`.
pub fn projection<'mcx>(
    estate: &mut EStateData<'mcx>,
    list: &NodeList<'mcx>,
    rel: &Relation<'mcx>,
    merge_action: bool,
) -> PgResult<State<'mcx>> {
    let (mcx, params) = (estate.es_query_cxt, estate.param_bind());
    let desc = rel.rd_att.clone();
    let build = match merge_action {
        true => ::execexpr::exec_build_merge_projection_info_subplans,
        false => ::execexpr::exec_build_projection_info_subplans,
    };
    ::executils::with_subplan_compile_env(estate, |env| {
        build(mcx, list, Some(&desc), params, env).map(Some)
    })
}

/// `ExecInitQual`.
pub fn qual<'mcx>(estate: &mut EStateData<'mcx>, list: &NodeList<'mcx>) -> PgResult<State<'mcx>> {
    let (mcx, params) = (estate.es_query_cxt, estate.param_bind());
    ::executils::with_subplan_compile_env(estate, |env| {
        ::execexpr::exec_init_qual_subplans(mcx, list, params, env)
    })
}

/// The new row in `new`, from the values set in `given` (the plan's row; nothing where they are evaluated, in `ecxt`,
/// whose slots the caller has set) and the row in `old`. Its values stay where they were found.
pub fn update<'mcx>(
    estate: &mut EStateData<'mcx>,
    projection: &mut UpdateProjection<'mcx>,
    ecxt: EcxtId,
    given: ExecSlotId,
    old: ExecSlotId,
    new: ExecSlotId,
) -> PgResult<()> {
    let given = match projection.set.as_mut() {
        None => given,
        Some((state, slot)) => {
            let state = state.as_deref_mut().expect("a projection");
            ::executils::exec_project_with_subplans(state, estate, ecxt, *slot)?;
            *slot
        }
    };
    clear(estate, new);
    let [given, old, new] = estate
        .es_tupleTable
        .get_disjoint_mut([given.0 as usize, old.0 as usize, new.0 as usize])
        .expect("three slots");
    ::exectuples::slot_getallattrs(given);
    ::exectuples::slot_getallattrs(old);
    let (given, old, row) = (given.base(), old.base(), new.base_mut());
    for (i, from) in projection.columns.iter().enumerate() {
        (row.tts_values[i], row.tts_isnull[i]) = match *from {
            From::Set(j) => (given.tts_values[j as usize], given.tts_isnull[j as usize]),
            From::Old => (old.tts_values[i], old.tts_isnull[i]),
            From::Dropped => (Datum::null(), true),
        };
    }
    ::exectuples::exec_store_virtual_tuple(new);
    Ok(())
}

impl<'mcx> ModifyNode<'mcx> {
    fn source(&self) -> &'mcx NodeList<'mcx> {
        let plan = self.plan.plan.lefttree.and_then(|p| p.as_plan());
        &plan.expect("ModifyTable has a subplan").targetlist
    }

    /// `ExecGetInsertNewTuple`.
    pub(super) fn inserted_row(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        plan: ExecSlotId,
    ) -> PgResult<ExecSlotId> {
        let mcx = estate.es_query_cxt;
        if !self.r(id).projected {
            self.init_insert(estate, id)?;
        }
        let new = self.r(id).new.expect("made above");
        if self.r(id).insert.is_some() {
            let ecxt = self.expr_context(estate);
            let e = estate.ecxt_mut(ecxt);
            (e.ecxt_scantuple, e.ecxt_innertuple, e.ecxt_outertuple) = (None, None, Some(plan));
            let state = self.r_mut(id).insert.as_deref_mut().expect("seen above");
            ::executils::exec_project_with_subplans(state, estate, ecxt, new)?;
            return Ok(new);
        }
        if estate.slot(new).kind() == estate.slot(plan).kind() {
            return Ok(plan);
        }
        let [to, from] = two(estate, new, plan);
        ::exectuples::exec_copy_slot(to, from, mcx, mcx)?;
        Ok(new)
    }

    /// `ExecInitInsertProjection`.
    fn init_insert(&mut self, estate: &mut EStateData<'mcx>, id: RelId) -> PgResult<()> {
        let mcx = estate.es_query_cxt;
        let source = self.source();
        let mut list = NodeList::with_capacity(mcx, source.len())?;
        for entry in source {
            if !entry.as_target_entry().expect("a target list").resjunk {
                list.lappend(mcx, entry)?;
            }
        }
        let rel = self.rel(id);
        check_plan_output(&rel, &list)?;
        let new = table_slot(estate, &rel);
        let insert = if list.len() < source.len() {
            projection(estate, &list, &rel, false)?
        } else {
            None
        };
        let r = self.r_mut(id);
        (r.new, r.insert, r.projected) = (Some(new), insert, true);
        Ok(())
    }

    /// `ExecInitUpdateProjection`.
    pub(super) fn init_update(&mut self, estate: &mut EStateData<'mcx>, id: RelId) -> PgResult<()> {
        if self.r(id).projected {
            return Ok(());
        }
        let rel = self.rel(id);
        let lists = &self.plan.updateColnosLists;
        let targets = lists.nth(self.r(id).list).as_int_list();
        let targets = targets.ok_or_else(|| -> Raise { internal("no updateColnos list") })?;
        let update = build_update(estate, self.source(), false, targets, &rel)?;
        let (old, new) = (table_slot(estate, &rel), table_slot(estate, &rel));
        let r = self.r_mut(id);
        (r.old, r.new, r.update, r.projected) = (Some(old), Some(new), Some(update), true);
        Ok(())
    }

    /// `ExecGetUpdateNewTuple`: the row in the relation's `new`, from the plan's row and the one in `old`.
    pub(super) fn updated_row(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        plan: ExecSlotId,
        old: ExecSlotId,
    ) -> PgResult<ExecSlotId> {
        let ecxt = self.expr_context(estate);
        let r = self.r_mut(id);
        let new = r.new.expect("projected");
        let projection = r.update.as_mut().expect("projected");
        update(estate, projection, ecxt, plan, old, new)?;
        Ok(new)
    }
}
