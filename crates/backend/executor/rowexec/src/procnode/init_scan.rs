//! ExecInitNode of scans (execProcnode.c).

use super::*;

pub(crate) fn init_seq_scan<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        PlanStateNode::SeqScan(::nodeseqscan::exec_init_seq_scan(
            mcx,
            node.as_seq_scan().unwrap(),
            estate,
            eflags,
        )?)
    })
}

pub(crate) fn init_sample_scan<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let state = ::nodesamplescan::exec_init_sample_scan(
            mcx,
            node.as_sample_scan().unwrap(),
            estate,
            eflags,
        )?;
        PlanStateNode::SampleScan(::mcx::alloc_in(mcx, state)?)
    })
}

pub(crate) fn init_function_scan<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let state = ::nodefunctionscan::exec_init_function_scan(
            mcx,
            node.as_function_scan().unwrap(),
            estate,
            eflags,
        )?;
        PlanStateNode::FunctionScan(::mcx::alloc_in(mcx, state)?)
    })
}

pub(crate) fn init_table_func_scan<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let state = ::nodetablefuncscan::exec_init_table_func_scan(
            mcx,
            node.as_table_func_scan().unwrap(),
            estate,
        )?;
        PlanStateNode::TableFuncScan(::mcx::alloc_in(mcx, state)?)
    })
}

pub(crate) fn init_values_scan<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let state =
            ::nodevaluesscan::exec_init_values_scan(mcx, node.as_values_scan().unwrap(), estate)?;
        PlanStateNode::ValuesScan(::mcx::alloc_in(mcx, state)?)
    })
}

pub(crate) fn init_foreign_scan<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let fs_plan = node.as_foreign_scan().unwrap();
        // Initialize any outer plan (nodeForeignscan.c:263).
        let outer = match exec_init_node(fs_plan.scan.plan.lefttree, estate, eflags)? {
            Some(o) => Some(::mcx::alloc_in(mcx, o)?),
            None => None,
        };
        let mut state = ::nodeforeignscan::exec_init_foreign_scan(mcx, fs_plan, estate, eflags)?;
        // a recheck writes nothing on the server
        let writes = fs_plan.operation != ::types_nodes::nodes_enums::CmdType::CMD_SELECT;
        if !(writes && estate.es_epq_active) {
            ::nodeforeignscan::exec_begin_foreign_scan(&mut state, estate, eflags)?;
        }
        PlanStateNode::ForeignScan(::mcx::alloc_in(mcx, ForeignScanNode { state, outer })?)
    })
}

pub(crate) fn init_cte_scan<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let cte_plan = node.as_cte_scan().unwrap();
        let idx = (cte_plan.ctePlanId - 1) as usize;
        let (scan_desc, sub_tlist) = {
            let cell = estate.es_subplanstates.get(idx).unwrap_or_else(|| {
                panic!(
                    "ExecInitCteScan (nodeCtescan.c): could not find plan for \
             ctePlanId {}",
                    cte_plan.ctePlanId
                )
            });
            // SAFETY: es_subplanstates cells are arena-live
            // *mut Option<PlanStateNode> installed by InitPlan.
            let sub = unsafe { &*cell.0.cast::<Option<PlanStateNode>>().as_ptr() }.as_ref();
            let sub_plan = estate
                .es_plannedstmt
                .expect("es_plannedstmt set before plan init")
                .subplans
                .nth(idx)
                // CTE subplans are parallel-restricted; never a NULL hole.
                .expect("CteScan subplan cell present")
                .as_plan()
                .expect("subplans cell is a plan tree");
            // the WITH query is absent while it runs: its own write may be what starts a recheck
            let desc = match sub {
                Some(sub) => sub.exec_get_result_type(sub_plan)?,
                None => crate::exec_type_from_tl(&sub_plan.targetlist)?,
            };
            (desc, &sub_plan.targetlist)
        };
        let state =
            ::nodectescan::exec_init_cte_scan(mcx, cte_plan, estate, eflags, scan_desc, sub_tlist)?;
        PlanStateNode::CteScan(::mcx::alloc_in(mcx, state)?)
    })
}

pub(crate) fn init_index_scan<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        PlanStateNode::IndexScan(::nodeindexscan::exec_init_index_scan(
            mcx,
            node.as_index_scan().unwrap(),
            estate,
            eflags,
        )?)
    })
}

pub(crate) fn init_tid_scan<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        PlanStateNode::TidScan(::nodetidscan::exec_init_tid_scan(
            mcx,
            node.as_tid_scan().unwrap(),
            estate,
            eflags,
        )?)
    })
}

pub(crate) fn init_tid_range_scan<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        PlanStateNode::TidRangeScan(::nodetidrangescan::exec_init_tid_range_scan(
            mcx,
            node.as_tid_range_scan().unwrap(),
            estate,
            eflags,
        )?)
    })
}

pub(crate) fn init_index_only_scan<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let ios = ::nodeindexonlyscan::exec_init_index_only_scan(
            mcx,
            node.as_index_only_scan().unwrap(),
            estate,
            eflags,
        )?;
        PlanStateNode::IndexOnlyScan(::mcx::alloc_in(mcx, ios)?)
    })
}

pub(crate) fn init_bitmap_heap_scan<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let bhs_plan = node.as_bitmap_heap_scan().unwrap();
        let rel = estate.exec_open_scan_relation(bhs_plan.scan.scanrelid, eflags)?;
        let bitmapqual = exec_init_node(bhs_plan.scan.plan.lefttree, estate, eflags)?
            .unwrap_or_else(|| {
                panic!("ExecInitBitmapHeapScan: BitmapHeapScan without a bitmapqual subplan")
            });
        let scan =
            ::nodebitmapheapscan::exec_init_bitmap_heap_scan_rel(mcx, bhs_plan, estate, rel)?;
        PlanStateNode::BitmapHeapScan(::mcx::alloc_in(
            mcx,
            BitmapHeapPlanState { scan, bitmapqual },
        )?)
    })
}

pub(crate) fn init_bitmap_index_scan<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        PlanStateNode::BitmapIndexScan(::nodebitmapindexscan::exec_init_bitmap_index_scan(
            mcx,
            node.as_bitmap_index_scan().unwrap(),
            estate,
            eflags,
        )?)
    })
}

pub(crate) fn init_bitmap_and<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let plan = node.as_bitmap_and().unwrap();
        PlanStateNode::BitmapAnd(::mcx::alloc_in(
            mcx,
            init_bitmap_combine(&plan.bitmapplans, estate, eflags)?,
        )?)
    })
}

pub(crate) fn init_bitmap_or<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let plan = node.as_bitmap_or().unwrap();
        // isshared only picks C's dsa allocator for the shared result
        // bitmap; thread-native needs no arm (see nodebitmapindexscan).
        PlanStateNode::BitmapOr(::mcx::alloc_in(
            mcx,
            init_bitmap_combine(&plan.bitmapplans, estate, eflags)?,
        )?)
    })
}

pub(crate) fn init_subquery_scan<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let sq_plan = node.as_subquery_scan().unwrap();
        debug_assert!(
            sq_plan.scan.plan.lefttree.is_none() && sq_plan.scan.plan.righttree.is_none()
        );
        let sub_node = sq_plan.subplan.unwrap_or_else(|| {
            panic!("ExecInitSubqueryScan (nodeSubqueryscan.c): SubqueryScan without a subplan")
        });
        let subplan = exec_init_node(Some(sub_node), estate, eflags)?
            .expect("SubqueryScan subplan initialized");
        let scan_desc = subplan.exec_get_result_type(sub_node.as_plan().unwrap())?;
        let ps_ExprContext = estate.exec_assign_expr_context();
        // Desc carrier only: scan_next repoints it at the subplan's slot.
        let ss_ScanTupleSlot =
            estate.exec_init_extra_tuple_slot(Some(scan_desc), TupleSlotKind::Virtual);
        let mut ss = ::execscan::ScanState {
            qual: None,
            ps_ProjInfo: None,
            ps_ExprContext,
            scanrelid: sq_plan.scan.scanrelid,
            ss_currentRelation: None,
            ss_currentScanDesc: None,
            ss_ScanTupleSlot,
            instr_idx: None,
        };
        // C ExecInitWholeRowVar reaches the subplan tlist through
        // state->parent; here it rides the compile env.
        let sub_tlist = &sub_node.as_plan().unwrap().targetlist;
        ::execscan::exec_assign_scan_projection_info_parent(
            mcx,
            estate,
            &mut ss,
            &sq_plan.scan.plan.targetlist,
            Some(sub_tlist),
        )?;
        ss.qual = {
            let pb = estate.param_bind();
            ::executils::with_subplan_compile_env_parent(estate, Some(sub_tlist), |env| {
                ::execexpr::exec_init_qual_subplans(mcx, &sq_plan.scan.plan.qual, pb, env)
            })?
        };
        PlanStateNode::SubqueryScan(::mcx::alloc_in(
            mcx,
            SubqueryScanNode {
                ss,
                subplan: ::mcx::alloc_in(mcx, subplan)?,
            },
        )?)
    })
}

pub(crate) fn init_work_table_scan<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let state = ::nodeworktablescan::exec_init_work_table_scan(
            mcx,
            node.as_work_table_scan().unwrap(),
            estate,
            eflags,
        )?;
        PlanStateNode::WorkTableScan(::mcx::alloc_in(mcx, state)?)
    })
}

pub(crate) fn init_named_tuplestore_scan<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let state = ::nodenamedtuplestorescan::exec_init_named_tuplestore_scan(
            mcx,
            node.as_named_tuplestore_scan().unwrap(),
            estate,
            eflags,
        )?;
        PlanStateNode::NamedTuplestoreScan(::mcx::alloc_in(mcx, state)?)
    })
}
