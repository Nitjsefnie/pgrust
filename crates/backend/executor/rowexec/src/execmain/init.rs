//! InitPlan and what ExecutorStart checks (execMain.c).

use super::*;

pub(crate) const ACL_SELECT: u64 = 1 << 1;

// ExecCheckXactReadOnly (execMain.c); temp-table writes pass (session-local).
pub(crate) fn exec_check_xact_read_only(pstmt: &PlannedStmt<'_>) -> PgResult<()> {
    for pi_node in pstmt.permInfos.iter() {
        let pi = pi_node.as_rte_permission_info().expect("permInfos cell");
        if pi.requiredPerms & !ACL_SELECT == 0 {
            continue;
        }
        let namespace_id = syscache_seams::lookup_pg_class_ls_shape::call(pi.relid)?
            .map(|s| s.relnamespace)
            .unwrap_or(::types_core::InvalidOid);
        if namespace_seams::is_temp_namespace::call(namespace_id) {
            continue;
        }
        xact::PreventCommandIfReadOnly(create_command_name(pstmt))?;
    }
    if pstmt.commandType != CmdType::CMD_SELECT || pstmt.hasModifyingCTE {
        xact::PreventCommandIfParallelMode(create_command_name(pstmt))?;
    }
    Ok(())
}

// CreateCommandName over a PlannedStmt: the CreateCommandTag commandType arm.
pub(crate) fn create_command_name(pstmt: &PlannedStmt<'_>) -> &'static str {
    use ::types_nodes::nodes_enums::LockClauseStrength::*;
    match pstmt.commandType {
        CmdType::CMD_SELECT => match pstmt
            .rowMarks
            .iter()
            .next()
            .and_then(|n| n.as_plan_row_mark())
            .map(|r| r.strength)
        {
            Some(LCS_FORKEYSHARE) => "SELECT FOR KEY SHARE",
            Some(LCS_FORSHARE) => "SELECT FOR SHARE",
            Some(LCS_FORNOKEYUPDATE) => "SELECT FOR NO KEY UPDATE",
            Some(LCS_FORUPDATE) => "SELECT FOR UPDATE",
            _ => "SELECT",
        },
        CmdType::CMD_INSERT => "INSERT",
        CmdType::CMD_UPDATE => "UPDATE",
        CmdType::CMD_DELETE => "DELETE",
        CmdType::CMD_MERGE => "MERGE",
        _ => "???",
    }
}

/// `ExecCheckPermissions` (ereport_on_violation arm only.
pub(crate) fn init_plan<'mcx>(
    data: &mut ExecData<'mcx>,
    pstmt: &'mcx PlannedStmt<'mcx>,
    operation: CmdType,
    eflags: i32,
) -> PgResult<Rc<TupleDescData<'static>>> {
    ::execmain_seams::exec_check_permissions::call(&pstmt.permInfos)?;
    let unpruned = pstmt.unprunableRelids.clone_in(data.estate.es_query_cxt)?;
    data.estate
        .exec_init_range_table(&pstmt.rtable, &pstmt.permInfos, unpruned)?;
    data.estate.es_plannedstmt = Some(pstmt);
    if !pstmt.partPruneInfos.is_nil() {
        ::execpartition::pruning::exec_do_initial_pruning(&mut data.estate)?;
    }
    if !pstmt.rowMarks.is_nil() {
        let estate = &mut data.estate;
        let n = estate.es_range_table_size as usize;
        ::mcx::pgvec_reserve(&mut estate.es_rowmarks, n)?;
        estate.es_rowmarks.extend(core::iter::repeat_n(None, n));
        for rc_node in &pstmt.rowMarks {
            let rc = rc_node
                .as_plan_row_mark()
                .expect("rowMarks cell is a PlanRowMark");
            if rc.isParent {
                continue;
            }
            let rte = estate.exec_rt_fetch(rc.rti);
            if rte.rtekind == types_nodes::parsenodes::RTEKind::RTE_RELATION
                && !estate.es_unpruned_relids.is_member(rc.rti as i32)
            {
                continue;
            }
            use types_nodes::plannodes::RowMarkType::*;
            match rc.markType {
                ROW_MARK_EXCLUSIVE
                | ROW_MARK_NOKEYEXCLUSIVE
                | ROW_MARK_SHARE
                | ROW_MARK_KEYSHARE
                | ROW_MARK_REFERENCE => {
                    let rel = estate.exec_get_range_table_relation(rc.rti, false)?;
                    check_valid_row_mark_rel(rel, rc.markType)?;
                }
                ROW_MARK_COPY => {}
            }
            let erm = ::executils::ExecRowMark {
                relid: rte.relid,
                rti: rc.rti,
                prti: rc.prti,
                rowmarkId: rc.rowmarkId,
                markType: rc.markType,
                strength: rc.strength,
                waitPolicy: rc.waitPolicy,
                ermActive: false,
                curCtid: ::types_tuple::ItemPointerData::default(),
            };
            let cell = &mut estate.es_rowmarks[(rc.rti - 1) as usize];
            debug_assert!(cell.is_none());
            *cell = Some(erm);
        }
    }
    if !pstmt.subplans.is_nil() {
        // Hooks precede the subplan-init loop: a subplan's own tree can hold nested SubPlan
        // expressions (plan_id strictly below its own, so the es_subplanstates lookup mirrors C's
        // incremental lappend order).
        data.estate.es_subplan_hook = Some(crate::nodesubplan::subplan_hook);
        data.estate.es_cte_proc_hook = Some(crate::nodesubplan::cte_proc_hook);
        data.estate.es_subplan_init_hook = Some(crate::nodesubplan::subplan_expr_init_hook);
        data.estate.es_subplan_eval_hook = Some(crate::nodesubplan::subplan_expr_eval_hook);
        for (i, subplan) in pstmt.subplans.iter().enumerate() {
            let mut sp_eflags = eflags
                & !(types_slot::EXEC_FLAG_REWIND | EXEC_FLAG_BACKWARD | types_slot::EXEC_FLAG_MARK);
            if pstmt.rewindPlanIDs.is_member((i + 1) as i32) {
                sp_eflags |= types_slot::EXEC_FLAG_REWIND;
            }
            // A NULL cell is ExecSerializePlan's parallel-unsafe hole: no init, and the None state
            // makes any reference loud in ExecInitSubPlan (C: ExecInitNode(NULL) == NULL).
            let ps = match subplan {
                Some(subplan) => Some(
                    exec_init_node(Some(subplan), &mut data.estate, sp_eflags)?
                        .expect("subplans cells are plan trees"),
                ),
                None => None,
            };
            // Arena-cell ownership (not a struct field) so the type-erased pointer never aliases a
            // live &mut ExecData.
            let mut cell = ::mcx::alloc_in(data.estate.es_query_cxt, ps)?;
            let raw: *mut Option<crate::PlanStateNode<'_>> = &mut *cell;
            core::mem::forget(cell);
            let cell = ::executils::SubplanStateCell(
                // SAFETY: raw comes from a live arena allocation.
                unsafe { core::ptr::NonNull::new_unchecked(raw) }.cast(),
            );
            data.estate.es_subplanstates.push(cell);
            // a WITH query that writes runs to its end even when nobody reads it to there
            if subplan.is_some_and(|p| p.as_modify_table().is_some_and(|m| !m.canSetTag)) {
                ::mcx::pgvec_reserve(&mut data.estate.es_auxmodifytables, 1)?;
                data.estate.es_auxmodifytables.push(cell);
            }
            data.estate
                .es_subplan_chg
                .push(::types_nodes::bitmapset::Bitmapset::empty());
        }
    }

    let plan_node = pstmt.planTree.expect("PlannedStmt without planTree");
    let planstate = exec_init_node(Some(plan_node), &mut data.estate, eflags)?
        .expect("ExecInitNode of a non-NULL planTree");

    let plan = plan_node.as_plan().expect("planTree is a Plan node");
    let mut tup_type = planstate.exec_get_result_type(plan)?;

    if operation == CmdType::CMD_SELECT {
        let junk_filter_needed = plan.targetlist.iter().any(|tle_node| {
            tle_node
                .as_target_entry()
                .expect("targetlist entry is a TargetEntry")
                .resjunk
        });
        if junk_filter_needed {
            let slot = data
                .estate
                .exec_init_extra_tuple_slot(None, types_slot::TupleSlotKind::Virtual);
            let clean = crate::exec_clean_type_from_tl(&plan.targetlist)?;
            tup_type = clean.clone();
            let j =
                execjunk::exec_init_junk_filter(&mut data.estate, &plan.targetlist, clean, slot)?;
            data.estate.es_junkFilter = Some(j);
        }
    }

    data.planstate = Some(planstate);
    Ok(tup_type)
}

// ExecPostprocessPlan (execMain.c): run wCTE ModifyTable subplans to completion so unread RETURNING
// rows still execute their modifications.
pub(crate) fn exec_postprocess_plan(estate: &mut EStateData<'_>) -> PgResult<()> {
    estate.es_direction = ScanDirection::ForwardScanDirection;
    for i in (0..estate.es_auxmodifytables.len()).rev() {
        let cell = estate.es_auxmodifytables[i];
        // SAFETY: an es_subplanstates cell installed by InitPlan on this estate.
        let slot = unsafe { &mut *cell.0.cast::<Option<PlanStateNode<'_>>>().as_ptr() };
        let mut ps = slot
            .take()
            .unwrap_or_else(|| panic!("recursive CTE plan execution (nodeCtescan.c)"));
        let result: PgResult<()> = (|| loop {
            estate.reset_per_tuple_expr_context();
            if exec_proc_node(&mut ps, estate)?.is_none() {
                return Ok(());
            }
        })();
        *slot = Some(ps);
        result?;
    }
    Ok(())
}

// CheckValidRowMarkRel (execMain.c); the FDW arm is loud.
pub(crate) fn check_valid_row_mark_rel(
    rel: &::types_rel::Relation<'_>,
    mark_type: ::types_nodes::plannodes::RowMarkType,
) -> PgResult<()> {
    use ::types_nodes::plannodes::RowMarkType;
    use ::types_rel::{
        RELKIND_FOREIGN_TABLE, RELKIND_MATVIEW, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION,
        RELKIND_SEQUENCE, RELKIND_TOASTVALUE, RELKIND_VIEW,
    };
    let what = match rel.rd_rel.relkind {
        RELKIND_RELATION | RELKIND_PARTITIONED_TABLE => return Ok(()),
        RELKIND_SEQUENCE => "sequence",
        RELKIND_TOASTVALUE => "TOAST relation",
        RELKIND_VIEW => "view",
        RELKIND_MATVIEW => {
            if mark_type == RowMarkType::ROW_MARK_REFERENCE {
                return Ok(());
            }
            "materialized view"
        }
        RELKIND_FOREIGN_TABLE => "foreign table",
        _ => "relation",
    };
    Err(cannot_lock_rows_in(what, rel))
}

#[track_caller]
#[cold]
#[inline(never)]
pub(crate) fn cannot_lock_rows_in(what: &str, rel: &::types_rel::Relation<'_>) -> Box<PgError> {
    use ::types_error::{ErrorLocation, ERRCODE_WRONG_OBJECT_TYPE};
    let relname = String::from_utf8_lossy(rel.rd_rel.relname.name_str()).into_owned();
    Box::new(
        PgError::error(format!("cannot lock rows in {what} \"{relname}\""))
            .with_sqlstate(ERRCODE_WRONG_OBJECT_TYPE)
            .with_error_location(ErrorLocation::new(
                file!(),
                line!() as i32,
                "CheckValidRowMarkRel",
            )),
    )
}
