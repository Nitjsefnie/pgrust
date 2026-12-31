//! ExecInitIndexScan (nodeIndexscan.c).

use super::*;

/// `ExecInitIndexScan`; opens both relations through the estate range table.
pub fn exec_init_index_scan<'mcx>(
    mcx: Mcx<'mcx>,
    node: &IndexScan<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<IndexScanState<'mcx>> {
    let rel = estate.exec_open_scan_relation(node.scan.scanrelid, eflags)?;
    // nodeIndexscan.c:973: plain EXPLAIN stops here.
    if eflags & EXEC_FLAG_EXPLAIN_ONLY != 0 {
        return exec_init_index_scan_explain_only(mcx, node, estate, rel);
    }
    let index_rel = indexam::index_open(
        mcx,
        node.indexid,
        index_lockmode(estate, node.scan.scanrelid),
    )?;
    exec_init_index_scan_rel(mcx, node, estate, rel, index_rel)
}

pub fn index_lockmode(estate: &EStateData<'_>, scanrelid: u32) -> types_rel::LOCKMODE {
    estate.exec_rt_fetch(scanrelid).rellockmode
}

/// ExecInitIndexScan's relation-independent head (nodeIndexscan.c:920-955):
/// expression context, scan slot, projection.
pub(super) fn init_scan_state<'mcx>(
    mcx: Mcx<'mcx>,
    node: &IndexScan<'mcx>,
    estate: &mut EStateData<'mcx>,
    rel: Relation<'mcx>,
) -> PgResult<ScanState<'mcx>> {
    debug_assert!(node.scan.plan.lefttree.is_none() && node.scan.plan.righttree.is_none());

    let ps_ExprContext = estate.exec_assign_expr_context();
    let kind = table_slot_callbacks(&rel);
    let ss_ScanTupleSlot = estate.exec_init_extra_tuple_slot(Some(rel.rd_att.clone()), kind);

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
    execscan::exec_assign_scan_projection_info(mcx, estate, &mut ss, &node.scan.plan.targetlist)?;
    Ok(ss)
}

/// ExecInitIndexScan under EXEC_FLAG_EXPLAIN_ONLY (nodeIndexscan.c:955-974): qual and indexqualorig
/// compile (their SubPlans are found now, as C), then return before index_open.
pub(super) fn exec_init_index_scan_explain_only<'mcx>(
    mcx: Mcx<'mcx>,
    node: &IndexScan<'mcx>,
    estate: &mut EStateData<'mcx>,
    rel: Relation<'mcx>,
) -> PgResult<IndexScanState<'mcx>> {
    let mut ss = init_scan_state(mcx, node, estate, rel)?;
    let params = estate.param_bind();
    let (qual, indexqualorig) =
        ::executils::with_subplan_compile_env(estate, |env| -> PgResult<_> {
            let qual = ::execexpr::exec_init_qual_subplans(mcx, &node.scan.plan.qual, params, env)?;
            let indexqualorig =
                ::execexpr::exec_init_qual_subplans(mcx, &node.indexqualorig, params, env)?;
            Ok((qual, indexqualorig))
        })?;
    ss.qual = qual;
    Ok(IndexScanState {
        ss,
        indexqualorig,
        iss_ScanDesc: None,
        iss_IndexOid: node.indexid,
        iss_RelationDesc: None,
        iss_ScanKeys: PgVec::new_in(mcx),
        iss_Runtime: None,
        iss_OrderBy: None,
        iss_OrderDir: order_dir(node.indexorderdir),
        iss_PlanNodeId: node.scan.plan.plan_node_id,
        iss_ParallelAware: node.scan.plan.parallel_aware,
    })
}

/// C divergence.
pub fn exec_init_index_scan_rel<'mcx>(
    mcx: Mcx<'mcx>,
    node: &IndexScan<'mcx>,
    estate: &mut EStateData<'mcx>,
    rel: Relation<'mcx>,
    index_rel: Relation<'mcx>,
) -> PgResult<IndexScanState<'mcx>> {
    let mut ss = init_scan_state(mcx, node, estate, rel)?;
    let params = estate.param_bind();
    let (qual, indexqualorig, iss_ScanKeys, iss_OrderBy, runtime_keys) =
        ::executils::with_subplan_compile_env(estate, |env| -> PgResult<_> {
            let qual = ::execexpr::exec_init_qual_subplans(mcx, &node.scan.plan.qual, params, env)?;
            let indexqualorig =
                ::execexpr::exec_init_qual_subplans(mcx, &node.indexqualorig, params, env)?;
            let mut runtime_keys: PgVec<'mcx, IndexRuntimeKeyInfo<'mcx>> = PgVec::new_in(mcx);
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
            // orderbyorig re-evaluation (xs_recheckorderby) can carry the same SubPlans the runtime
            // keys do.
            let orderby = if orderby_keys.is_empty() {
                None
            } else {
                Some(::mcx::alloc_in(
                    mcx,
                    init_orderby_state(mcx, node, params, orderby_keys, env)?,
                )?)
            };
            Ok((qual, indexqualorig, scan_keys, orderby, runtime_keys))
        })?;
    ss.qual = qual;
    let iss_Runtime = if runtime_keys.is_empty() {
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

    Ok(IndexScanState {
        ss,
        indexqualorig,
        iss_ScanDesc: None,
        iss_IndexOid: index_rel.rd_id,
        iss_RelationDesc: Some(index_rel),
        iss_ScanKeys,
        iss_Runtime,
        iss_OrderBy,
        iss_OrderDir: order_dir(node.indexorderdir),
        iss_PlanNodeId: node.scan.plan.plan_node_id,
        iss_ParallelAware: node.scan.plan.parallel_aware,
        // Default refuse.
    })
}

/// ExecInitIndexScan's ORDER BY section (nodeIndexscan.c:1016-1070): sort support from
/// indexorderbyops, type len/byval from the original exprs, the reorder pairing heap
/// (reorderqueue_cmp inverts cmp_orderbyvals.
pub(super) fn init_orderby_state<'mcx>(
    mcx: Mcx<'mcx>,
    node: &IndexScan<'mcx>,
    params: ParamBind<'mcx>,
    orderby_keys: PgVec<'mcx, ScanKeyData>,
    sub: Option<::execexpr::SubplanCompileEnv>,
) -> PgResult<OrderByState<'mcx>> {
    let n = orderby_keys.len();
    debug_assert_eq!(n, node.indexorderbyops.len());
    debug_assert_eq!(n, node.indexorderbyorig.len());
    let mut sort_support: PgVec<'mcx, SortSupport> = PgVec::new_in(mcx);
    let mut typbyvals: PgVec<'mcx, bool> = PgVec::new_in(mcx);
    let mut typlens: PgVec<'mcx, i16> = PgVec::new_in(mcx);
    let mut orderbyorig: PgVec<'mcx, PgBox<'mcx, ExprState<'mcx>>> = PgVec::new_in(mcx);
    for (orderbyop, orderbyexpr) in node
        .indexorderbyops
        .iter()
        .zip(node.indexorderbyorig.iter())
    {
        let init = SortSupportInit {
            ssup_collation: ::nodes_core::node_funcs::expr_collation(orderbyexpr),
            // cmp_orderbyvals supports NULLS LAST only.
            ssup_nulls_first: false,
            ssup_attno: 0,
        };
        sort_support.push(prepare_sort_support_from_ordering_op(orderbyop, &init)?);
        let (typlen, typbyval) =
            lsyscache::get_typlenbyval(::nodes_core::node_funcs::expr_type(orderbyexpr))?;
        typlens.push(typlen);
        typbyvals.push(typbyval);
        orderbyorig.push(
            ::execexpr::exec_init_expr_subplans(mcx, Some(orderbyexpr), params, sub)?
                .expect("orderby expr compiles"),
        );
    }
    let mut values: PgVec<'mcx, Datum> = PgVec::new_in(mcx);
    ::mcx::pgvec_resize(&mut values, n, Datum::null())?;
    let mut nulls: PgVec<'mcx, bool> = PgVec::new_in(mcx);
    ::mcx::pgvec_resize(&mut nulls, n, true)?;
    let mut cmp_ssup: PgVec<'mcx, SortSupport> = PgVec::new_in(mcx);
    cmp_ssup.extend(sort_support.iter().copied());
    let cmp: ReorderCmp<'mcx> = Box::new(move |a, b| {
        cmp_orderbyvals(
            &b.orderbyvals,
            &b.orderbynulls,
            &a.orderbyvals,
            &a.orderbynulls,
            &cmp_ssup,
        )
    });
    Ok(OrderByState {
        keys: orderby_keys,
        orderbyorig,
        sort_support,
        typbyvals,
        typlens,
        values,
        nulls,
        queue: PairingHeap::new(cmp),
        reached_end: false,
    })
}

pub(super) fn order_dir(dir: i32) -> ScanDirection {
    match dir {
        -1 => ScanDirection::BackwardScanDirection,
        0 => ScanDirection::NoMovementScanDirection,
        1 => ScanDirection::ForwardScanDirection,
        other => panic!("invalid indexorderdir {other}"),
    }
}
