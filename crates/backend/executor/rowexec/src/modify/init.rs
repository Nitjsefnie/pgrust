//! `ExecInitModifyTable`: the relations, the subplan, then what the plan lists for each relation.

use ::executils::{EStateData, EpqRowMarkFetch};
use ::mcx::PgVec;
use ::nodelockrows::find_junk_attribute_in_tlist as junk;
use ::types_error::PgResult;
use ::types_nodes::bitmapset::Bitmapset;
use ::types_nodes::list::{IntList, NodeList};
use ::types_nodes::nodes_enums::CmdType;
use ::types_nodes::parsenodes::RTEKind;
use ::types_nodes::plannodes::{ModifyTable, RowMarkType};
use ::types_nodes::primnodes::MergeAction;
use ::types_nodes::{Node, OnConflictAction};
use ::types_rel::*;
use ::types_slot::{TupleSlotKind, EXEC_FLAG_BACKWARD, EXEC_FLAG_EXPLAIN_ONLY, EXEC_FLAG_MARK};

use super::errors::{self, internal};
use super::leaf::Renumber;
use super::project::{build_update, projection, qual};
use super::state::*;
use crate::epq::EpqState;

/// A condition as the planner leaves it, a list of its parts.
pub fn qual_list<'mcx>(node: Node<'mcx>) -> PgResult<&'mcx NodeList<'mcx>> {
    node.as_list()
        .ok_or_else(|| internal("a condition is not a list"))
}

pub fn list_at<'mcx>(lists: &'mcx NodeList<'mcx>, at: usize) -> PgResult<&'mcx NodeList<'mcx>> {
    qual_list(lists.nth(at))
}

impl<'mcx> ResultRel<'mcx> {
    /// `InitResultRelInfo`.
    pub fn new(
        estate: &mut EStateData<'mcx>,
        rel: Relation<'mcx>,
        rti: u32,
        child: bool,
    ) -> PgResult<Self> {
        let mcx = estate.es_query_cxt;
        let trigdesc = match rel.rd_hastriggers {
            true => ::relcache_seams::relation_get_trigger_desc::call(rel.rd_id)?,
            false => None,
        };
        if !child {
            // AFTER triggers of the statement are fired with this copy
            ::mcx::pgvec_reserve(&mut estate.es_trig_result_descs, 1)?;
            estate
                .es_trig_result_descs
                .push((rel.rd_id, trigdesc.clone()));
        }
        Ok(ResultRel {
            tuple_lock: ::catalog::IsInplaceUpdateOid(rel.rd_id),
            rel,
            rti,
            opened: usize::MAX,
            child,
            rowid: 0,
            projected: false,
            old: None,
            new: None,
            insert: None,
            update: None,
            list: 0,
            returning: None,
            returning_slot: None,
            nulls: None,
            trigger_old: None,
            routed: None,
            indexes: None,
            checks: None,
            virtual_nn: None,
            generated: None,
            generated_update: None,
            partition_check: None,
            options: PgVec::new_in(mcx),
            trigdesc,
            fmgr: Default::default(),
            when: Default::default(),
            updated: None,
            to_root: None,
            from_root: None,
            arbiters: PgVec::new_in(mcx),
            conflict: None,
            actions: None,
            foreign: None,
            direct: false,
        })
    }

    /// `ExecInitResultRelation`.
    fn open(estate: &mut EStateData<'mcx>, rti: u32, child: bool) -> PgResult<Self> {
        estate.exec_init_result_relation(rti)?;
        let rel = estate.exec_get_range_table_relation(rti, true)?.alias();
        let opened = estate.es_opened_result_relations.len() - 1;
        let r = ResultRel::new(estate, rel, rti, child)?;
        Ok(ResultRel { opened, ..r })
    }
}

pub fn init<'mcx>(
    plan: &'mcx ModifyTable<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<ModifyNode<'mcx>> {
    debug_assert!(eflags & (EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK) == 0);
    let mcx = estate.es_query_cxt;
    let source = plan.plan.lefttree.and_then(|p| p.as_plan());
    let source = source.ok_or_else(|| internal("ModifyTable has no subplan"))?;
    let list = &source.targetlist;
    let apart = plan.rootRelation > 0;
    let root = match apart {
        true => Some(ResultRel::open(estate, plan.rootRelation, false)?),
        false => None,
    };
    let mut rels = PgVec::new_in(mcx);
    let mut keep = |estate: &mut EStateData<'mcx>, at: usize| -> PgResult<()> {
        let mut r = ResultRel::open(estate, plan.resultRelations.nth(at) as u32, apart)?;
        r.list = at;
        ::mcx::pgvec_reserve(&mut rels, 1)?;
        rels.push(r);
        Ok(())
    };
    let mut kept = 0;
    for (i, rti) in plan.resultRelations.iter().enumerate() {
        if estate.es_unpruned_relids.is_member(rti) {
            keep(estate, i)?;
            kept += 1;
        }
    }
    if kept == 0 {
        // statement triggers and a MERGE's inserts need one even when all are pruned
        keep(estate, 0)?;
    }
    let mut named = Bitmapset::empty();
    let target = root.as_ref().unwrap_or(&rels[0]);
    if let Some(columns) = super::columns::named(estate, target.rti) {
        named = columns.insertedCols.clone_in(mcx)?;
        for c in columns.updatedCols.iter() {
            named.add_member(mcx, c)?;
        }
    }
    let (mut capture, mut conflict_capture) = (None, None);
    let on_conflict_update = plan.onConflictAction == OnConflictAction::ONCONFLICT_UPDATE as u32;
    if let Some(desc) = target
        .trigdesc
        .as_deref()
        .filter(|_| eflags & EXEC_FLAG_EXPLAIN_ONLY == 0)
    {
        let make = |command| ::trigger::MakeTransitionCaptureState(desc, target.rel.rd_id, command);
        capture = make(plan.operation)?;
        if on_conflict_update {
            conflict_capture = make(CmdType::CMD_UPDATE)?;
        }
    }
    let any = ::types_snapshot::SnapshotData::sentinel(mcx, ::types_snapshot::SNAPSHOT_ANY);
    let epq = EpqState {
        plan: plan.plan.lefttree,
        recheck: None,
        result_rti: rels[0].rti,
        epq_param: plan.epqParam,
        subplanstates: PgVec::new_in(mcx),
        subplan_chg: PgVec::new_in(mcx),
        param_subplans: PgVec::new_in(mcx),
        param_vals: PgVec::new_in(mcx),
        fresh_subplanstates: PgVec::new_in(mcx),
    };
    for r in rels.iter() {
        check_valid(estate, plan, r, plan.operation, Some(r.list))?;
    }
    let subplan = crate::procnode::exec_init_node(plan.plan.lefttree, estate, eflags)?;
    let mut mt = ModifyNode {
        plan,
        subplan: subplan.ok_or_else(|| internal("ModifyTable has no subplan"))?,
        epq,
        epq_subs: None,
        row_marks: row_marks(plan, estate, list)?,
        rels,
        root,
        leaves: PgVec::new_in(mcx),
        routes: PgVec::new_in(mcx),
        router: None,
        last: 0,
        last_oid: 0,
        oid_column: junk(list, "tableoid"),
        started: false,
        done: false,
        ecxt: None,
        returning_slot: None,
        root_slot: None,
        capture,
        conflict_capture,
        action: None,
        subcommands: Subcommands::default(),
        pending: None,
        no_source: None,
        any: Some(std::rc::Rc::new(any)),
        named,
        instr: None,
        merged: Merged::default(),
    };
    mt.begin_foreign(estate, eflags)?;
    if plan.operation != CmdType::CMD_INSERT {
        for r in mt.rels.iter_mut() {
            let kind = r.rel.rd_rel.relkind;
            let (name, needed) = match kind {
                RELKIND_RELATION | RELKIND_MATVIEW => ("ctid", true),
                RELKIND_PARTITIONED_TABLE => ("ctid", false),
                // a DELETE has it for its triggers alone
                RELKIND_FOREIGN_TABLE => (
                    "wholerow",
                    plan.operation != CmdType::CMD_DELETE
                        && !plan.fdwDirectModifyPlans.is_member(r.list as i32),
                ),
                _ => ("wholerow", true),
            };
            r.rowid = junk(list, name);
            if needed && r.rowid == 0 {
                return Err(internal(format!("could not find junk {name} column")));
            }
        }
    } else if mt.r(RelId::Root).rel.rd_rel.relkind == RELKIND_PARTITIONED_TABLE {
        mt.init_router(estate)?;
    }
    if !plan.returningLists.is_nil() {
        let desc = ::execscan::exec_type_from_tl(mcx, &plan.plan.targetlist)?;
        let slot = estate.exec_init_extra_tuple_slot(Some(desc), TupleSlotKind::Virtual);
        mt.returning_slot = Some(slot);
    }
    let same = Renumber {
        map: None,
        first: 0,
        row_type: 0,
    };
    for i in 0..mt.rels.len() {
        let (id, at) = (RelId::Plan(i), mt.rels[i].list);
        mt.init_options(estate, id, at, &same)?;
        mt.init_returning(estate, id, at, &same)?;
    }
    if plan.onConflictAction != OnConflictAction::ONCONFLICT_NONE as u32 {
        ::mcx::pgvec_reserve(&mut mt.rels[0].arbiters, plan.arbiterIndexes.len())?;
        mt.rels[0].arbiters.extend(plan.arbiterIndexes.iter());
    }
    if on_conflict_update {
        let rel = mt.rel(RelId::Plan(0));
        let only = plan.onConflictWhere.map(qual_list).transpose()?;
        let set = conflict_set(
            estate,
            &rel,
            &plan.onConflictSet,
            &plan.onConflictCols,
            only,
        )?;
        mt.rels[0].conflict = Some(set);
    }
    if plan.operation == CmdType::CMD_MERGE {
        mt.init_merge(estate)?;
    }
    Ok(mt)
}

/// How a recheck finds again the rows of the other relations of the join (ExecBuildAuxRowMark).
fn row_marks<'mcx>(
    plan: &ModifyTable<'mcx>,
    estate: &EStateData<'mcx>,
    list: &NodeList<'mcx>,
) -> PgResult<PgVec<'mcx, (u32, EpqRowMarkFetch)>> {
    let mut out = PgVec::new_in(estate.es_query_cxt);
    let find = |name: String| match junk(list, &name) {
        0 => Err(internal(format!("could not find junk {name} column"))),
        n => Ok(n),
    };
    for mark in &plan.rowMarks {
        let mark = mark.as_plan_row_mark().expect("a list of row marks");
        let pruned = estate.exec_rt_fetch(mark.rti).rtekind == RTEKind::RTE_RELATION
            && !estate.es_unpruned_relids.is_member(mark.rti as i32);
        if mark.isParent || pruned {
            continue;
        }
        let of = mark.rowmarkId;
        // the children of one mark share its columns, and the row's table tells them apart
        let toid_attno = match mark.rti != mark.prti {
            true => find(format!("tableoid{of}"))?,
            false => 0,
        };
        let fetch = match mark.markType == RowMarkType::ROW_MARK_COPY {
            true => EpqRowMarkFetch::Copy {
                whole_attno: find(format!("wholerow{of}"))?,
                toid_attno,
            },
            false => EpqRowMarkFetch::Reference {
                ctid_attno: find(format!("ctid{of}"))?,
                toid_attno,
            },
        };
        ::mcx::pgvec_reserve(&mut out, 1)?;
        out.push((mark.rti, fetch));
    }
    Ok(out)
}

/// `CheckValidResultRel`: `r` may be written by `command`, or by the plan's actions for its relation `actions`.
fn check_valid<'mcx>(
    estate: &EStateData<'mcx>,
    plan: &'mcx ModifyTable<'mcx>,
    r: &ResultRel<'mcx>,
    command: CmdType,
    actions: Option<usize>,
) -> PgResult<()> {
    let (rel, mcx) = (&r.rel, estate.es_query_cxt);
    let merge = command == CmdType::CMD_MERGE;
    let commands: PgVec<'mcx, CmdType> = {
        let mut commands = PgVec::new_in(mcx);
        ::mcx::pgvec_reserve(&mut commands, 1)?;
        match actions.filter(|_| merge) {
            None => commands.push(command),
            Some(at) => {
                let list = list_at(&plan.mergeActionLists, at)?;
                ::mcx::pgvec_reserve(&mut commands, list.len())?;
                commands.extend(list.iter().map(|a| action_of(a).commandType));
            }
        }
        commands
    };
    let replica = ::execreplication_seams::check_cmd_replica_identity::call;
    match rel.rd_rel.relkind {
        RELKIND_RELATION | RELKIND_PARTITIONED_TABLE => {
            for &command in commands.iter() {
                replica(mcx, rel, command)?;
            }
            if plan.onConflictAction == OnConflictAction::ONCONFLICT_UPDATE as u32 {
                replica(mcx, rel, CmdType::CMD_UPDATE)?;
            }
            Ok(())
        }
        RELKIND_VIEW => {
            let desc = r.trigdesc.as_deref();
            for &command in commands.iter() {
                let instead = desc.is_some_and(|t| match command {
                    CmdType::CMD_INSERT => t.trig_insert_instead_row,
                    CmdType::CMD_UPDATE => t.trig_update_instead_row,
                    CmdType::CMD_DELETE => t.trig_delete_instead_row,
                    _ => true,
                });
                if !instead && command != CmdType::CMD_NOTHING {
                    return Err(errors::view_without_trigger(rel, command, merge));
                }
            }
            Ok(())
        }
        RELKIND_MATVIEW if ::matview_seams::matview_maintenance_is_enabled::call() => Ok(()),
        RELKIND_MATVIEW => Err(errors::cannot_change("materialized view", rel)),
        RELKIND_FOREIGN_TABLE => {
            let kind = ::foreigncmds_seams::get_fdw_routine_by_rel_id::call(mcx, rel.rd_id)?;
            for &command in commands.iter() {
                ::nodemodifytable::check_valid_foreign_result_rel(mcx, rel, command, kind)?;
            }
            Ok(())
        }
        RELKIND_SEQUENCE => Err(errors::cannot_change("sequence", rel)),
        RELKIND_TOASTVALUE => Err(errors::cannot_change("TOAST relation", rel)),
        _ => Err(errors::cannot_change("relation", rel)),
    }
}

pub fn action_of<'mcx>(node: Node<'mcx>) -> &'mcx MergeAction<'mcx> {
    node.as_merge_action().expect("a list of actions")
}

/// `OnConflictSetState` for `rel`, from lists that name its columns.
pub fn conflict_set<'mcx>(
    estate: &mut EStateData<'mcx>,
    rel: &Relation<'mcx>,
    set: &NodeList<'mcx>,
    columns: &IntList<'mcx>,
    only: Option<&NodeList<'mcx>>,
) -> PgResult<ConflictSet<'mcx>> {
    Ok(ConflictSet {
        existing: table_slot(estate, rel),
        new: table_slot(estate, rel),
        set: build_update(estate, set, true, columns, rel)?,
        only: match only {
            Some(only) => qual(estate, only)?,
            None => None,
        },
    })
}

impl<'mcx> ModifyNode<'mcx> {
    pub(super) fn check_target(
        &self,
        estate: &EStateData<'mcx>,
        id: RelId,
        command: CmdType,
        actions: Option<usize>,
    ) -> PgResult<()> {
        check_valid(estate, self.plan, self.r(id), command, actions)
    }

    /// The plan's checks for its relation `at`, for `id`.
    pub(super) fn init_options(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        at: usize,
        renumber: &Renumber<'_>,
    ) -> PgResult<()> {
        if self.plan.withCheckOptionLists.is_nil() {
            return Ok(());
        }
        let mcx = estate.es_query_cxt;
        for option in list_at(&self.plan.withCheckOptionLists, at)? {
            let option = option.as_with_check_option().expect("a list of checks");
            let state = match option.qual {
                Some(list) => {
                    let list = renumber.list(mcx, qual_list(list)?, false)?;
                    qual(estate, &list)?
                }
                None => None,
            };
            let options = &mut self.r_mut(id).options;
            ::mcx::pgvec_reserve(options, 1)?;
            options.push(Check {
                kind: option.kind,
                relname: option.relname.unwrap_or_default(),
                polname: option.polname,
                qual: state,
            });
        }
        Ok(())
    }

    /// The plan's RETURNING list for its relation `at`, for `id`.
    pub(super) fn init_returning(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        at: usize,
        renumber: &Renumber<'_>,
    ) -> PgResult<()> {
        if self.plan.returningLists.is_nil() {
            return Ok(());
        }
        let list = list_at(&self.plan.returningLists, at)?;
        let list = renumber.list(estate.es_query_cxt, list, false)?;
        let merge = self.plan.operation == CmdType::CMD_MERGE;
        let rel = self.rel(id);
        self.r_mut(id).returning = projection(estate, &list, &rel, merge)?;
        Ok(())
    }
}
