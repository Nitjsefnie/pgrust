//! ExecInitIndexOnlyScan (nodeIndexonlyscan.c).

use super::*;

/// `ExecInitIndexOnlyScan`; opens both relations through the estate range table.
pub fn exec_init_index_only_scan<'mcx>(
    mcx: Mcx<'mcx>,
    node: &IndexOnlyScan<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<IndexOnlyScanState<'mcx>> {
    let rel = estate.exec_open_scan_relation(node.scan.scanrelid, eflags)?;
    // nodeIndexonlyscan.c:609: plain EXPLAIN stops here.
    if eflags & EXEC_FLAG_EXPLAIN_ONLY != 0 {
        return exec_init_index_only_scan_explain_only(mcx, node, estate, rel);
    }
    // C nodeIndexonlyscan.c:608: rellockmode unconditionally.
    let index_rel = indexam::index_open(
        mcx,
        node.indexid,
        ::nodeindexscan::index_lockmode(estate, node.scan.scanrelid),
    )?;
    exec_init_index_only_scan_rel(mcx, node, estate, rel, index_rel)
}

/// ExecInitIndexOnlyScan under EXEC_FLAG_EXPLAIN_ONLY (nodeIndexonlyscan.c: 560-609): slots,
/// projection and the qual/recheckqual compile (their SubPlans are found now, as C), then return
/// before index_open.
pub fn exec_init_index_only_scan_explain_only<'mcx>(
    mcx: Mcx<'mcx>,
    node: &IndexOnlyScan<'mcx>,
    estate: &mut EStateData<'mcx>,
    rel: Relation<'mcx>,
) -> PgResult<IndexOnlyScanState<'mcx>> {
    let ps_ExprContext = estate.exec_assign_expr_context();
    let tup_desc = execscan::exec_type_from_tl(mcx, &node.indextlist)?;
    let ss_ScanTupleSlot =
        estate.exec_init_extra_tuple_slot(Some(tup_desc.clone()), TupleSlotKind::Virtual);
    let table_kind = table_slot_callbacks(&rel);
    let ioss_TableSlot = estate.exec_init_extra_tuple_slot(Some(rel.rd_att.clone()), table_kind);
    let mut ss = ScanState {
        qual: None,
        ps_ProjInfo: None,
        ps_ExprContext,
        scanrelid: node.scan.scanrelid,
        ss_currentRelation: Some(rel),
        ss_currentScanDesc: None,
        ss_ScanTupleSlot,
        instr_idx: None,
    };
    ss.ps_ProjInfo = execscan::exec_conditional_assign_projection_info(
        mcx,
        estate,
        &node.scan.plan.targetlist,
        INDEX_VAR as u32,
        &tup_desc,
    )?;
    let params = estate.param_bind();
    let (qual, recheckqual) =
        ::executils::with_subplan_compile_env(estate, |env| -> ::types_error::PgResult<_> {
            let qual = ::execexpr::exec_init_qual_subplans(mcx, &node.scan.plan.qual, params, env)?;
            let recheckqual =
                ::execexpr::exec_init_qual_subplans(mcx, &node.recheckqual, params, env)?;
            Ok((qual, recheckqual))
        })?;
    ss.qual = qual;
    Ok(IndexOnlyScanState {
        ss,
        recheckqual,
        ioss_ScanDesc: None,
        ioss_IndexOid: node.indexid,
        ioss_RelationDesc: None,
        ioss_ScanKeys: PgVec::new_in(mcx),
        ioss_OrderByKeys: PgVec::new_in(mcx),
        ioss_Runtime: None,
        ioss_TableSlot,
        ioss_OrderDir: order_dir(node.indexorderdir),
        ioss_NameCStringAttNums: PgVec::new_in(mcx).into_boxed_slice(),
        ioss_VMBuffer: VmBuffer::new(),
        ioss_PlanNodeId: node.scan.plan.plan_node_id,
        ioss_ParallelAware: node.scan.plan.parallel_aware,
    })
}

/// C divergence.
pub fn exec_init_index_only_scan_rel<'mcx>(
    mcx: Mcx<'mcx>,
    node: &IndexOnlyScan<'mcx>,
    estate: &mut EStateData<'mcx>,
    rel: Relation<'mcx>,
    index_rel: Relation<'mcx>,
) -> PgResult<IndexOnlyScanState<'mcx>> {
    debug_assert!(node.scan.plan.lefttree.is_none() && node.scan.plan.righttree.is_none());

    let ps_ExprContext = estate.exec_assign_expr_context();

    // Scan type from the planner's indextlist, not the index's physical
    // descriptor (storage types differ, e.g. btree name_ops).
    let tup_desc = execscan::exec_type_from_tl(mcx, &node.indextlist)?;
    let ss_ScanTupleSlot =
        estate.exec_init_extra_tuple_slot(Some(tup_desc.clone()), TupleSlotKind::Virtual);

    let table_kind = table_slot_callbacks(&rel);
    let ioss_TableSlot = estate.exec_init_extra_tuple_slot(Some(rel.rd_att.clone()), table_kind);

    let mut ss = ScanState {
        qual: None,
        ps_ProjInfo: None,
        ps_ExprContext,
        scanrelid: node.scan.scanrelid,
        ss_currentRelation: Some(rel),
        ss_currentScanDesc: None,
        ss_ScanTupleSlot,
        instr_idx: None,
    };
    // ExecAssignScanProjectionInfoWithVarno(INDEX_VAR).
    ss.ps_ProjInfo = execscan::exec_conditional_assign_projection_info(
        mcx,
        estate,
        &node.scan.plan.targetlist,
        INDEX_VAR as u32,
        &tup_desc,
    )?;
    let params = estate.param_bind();
    let (qual, recheckqual, ioss_ScanKeys, ioss_OrderByKeys, runtime_keys) =
        ::executils::with_subplan_compile_env(estate, |env| -> ::types_error::PgResult<_> {
            let qual = ::execexpr::exec_init_qual_subplans(mcx, &node.scan.plan.qual, params, env)?;
            let recheckqual =
                ::execexpr::exec_init_qual_subplans(mcx, &node.recheckqual, params, env)?;
            let mut runtime_keys = PgVec::new_in(mcx);
            let scan_keys = exec_index_build_scan_keys(
                mcx,
                &index_rel,
                &node.indexqual,
                params,
                false,
                &mut runtime_keys,
                None,
                env,
            )?;
            // ORDER BY exprs become scankeys the same way (SK_ORDER_BY).
            let orderby_keys = exec_index_build_scan_keys(
                mcx,
                &index_rel,
                &node.indexorderby,
                params,
                true,
                &mut runtime_keys,
                None,
                env,
            )?;
            Ok((qual, recheckqual, scan_keys, orderby_keys, runtime_keys))
        })?;
    ss.qual = qual;
    let ioss_Runtime = if runtime_keys.is_empty() {
        None
    } else {
        Some(::mcx::alloc_in(
            mcx,
            RuntimeKeysState {
                keys: runtime_keys,
                ready: false,
                ecxt: estate.exec_assign_expr_context(),
            },
        )?)
    };
    let ioss_NameCStringAttNums = name_cstring_attnums(mcx, &index_rel)?;

    Ok(IndexOnlyScanState {
        ss,
        recheckqual,
        ioss_ScanDesc: None,
        ioss_IndexOid: index_rel.rd_id,
        ioss_RelationDesc: Some(index_rel),
        ioss_ScanKeys,
        ioss_OrderByKeys,
        ioss_Runtime,
        ioss_TableSlot,
        ioss_OrderDir: order_dir(node.indexorderdir),
        ioss_NameCStringAttNums,
        ioss_VMBuffer: VmBuffer::new(),
        ioss_PlanNodeId: node.scan.plan.plan_node_id,
        ioss_ParallelAware: node.scan.plan.parallel_aware,
        // Default refuse; `exec_init_index_only_scan` sets it from eflags.
    })
}

// Btree name_ops stores cstrings for NAMEOID key columns.
pub(super) fn name_cstring_attnums<'mcx>(
    mcx: Mcx<'mcx>,
    index_rel: &Relation<'mcx>,
) -> PgResult<PgBox<'mcx, [AttrNumber]>> {
    let mut attnums = PgVec::new_in(mcx);
    let indnkeyatts = index_rel.indnkeyatts();
    for attnum in 0..indnkeyatts as usize {
        if index_rel.rd_att.attrs[attnum].atttypid == CSTRINGOID
            && index_rel.rd_opcintype[attnum] == NAMEOID
        {
            attnums.push(attnum as AttrNumber);
        }
    }
    Ok(attnums.into_boxed_slice())
}

pub(super) fn order_dir(dir: i32) -> ScanDirection {
    match dir {
        -1 => ScanDirection::BackwardScanDirection,
        0 => ScanDirection::NoMovementScanDirection,
        1 => ScanDirection::ForwardScanDirection,
        other => panic!("invalid indexorderdir {other}"),
    }
}
