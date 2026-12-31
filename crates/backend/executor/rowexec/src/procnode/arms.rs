//! ExecProcNode of each node (execProcnode.c).

use super::*;

#[inline(never)]
pub(crate) fn gather_arm<'mcx>(
    g: &mut PgBox<'mcx, GatherNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    let g = &mut **g;
    crate::gather::exec_gather(&mut g.state, &mut g.outer, estate)
}

pub(crate) type ProcResult = PgResult<Option<ExecSlotId>>;

#[inline(never)]
pub(crate) fn result_arm<'mcx>(
    rs: &mut ResultState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    exec_result(rs, estate)
}

#[inline(never)]
pub(crate) fn project_set_arm<'mcx>(
    ps: &mut PgBox<'mcx, ProjectSetState<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    exec_project_set(ps, estate)
}

#[inline(never)]
pub(crate) fn seq_scan_arm<'mcx>(
    ss: &mut ::nodeseqscan::SeqScanState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    ::nodeseqscan::exec_seq_scan(ss, estate)
}

#[inline(never)]
pub(crate) fn sample_scan_arm<'mcx>(
    ss: &mut PgBox<'mcx, ::nodesamplescan::SampleScanState<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    ::nodesamplescan::exec_sample_scan(ss, estate)
}

#[inline(never)]
pub(crate) fn function_scan_arm<'mcx>(
    fs: &mut PgBox<'mcx, ::nodefunctionscan::FunctionScanState<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    ::nodefunctionscan::exec_function_scan(fs, estate)
}

#[inline(never)]
pub(crate) fn table_func_scan_arm<'mcx>(
    ts: &mut PgBox<'mcx, ::nodetablefuncscan::TableFuncScanState<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    ::nodetablefuncscan::exec_table_func_scan(ts, estate)
}

#[inline(never)]
pub(crate) fn values_scan_arm<'mcx>(
    vs: &mut PgBox<'mcx, ::nodevaluesscan::ValuesScanState<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    ::nodevaluesscan::exec_values_scan(vs, estate)
}

#[inline(never)]
pub(crate) fn foreign_scan_arm<'mcx>(
    fs: &mut PgBox<'mcx, ForeignScanNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let fs = &mut **fs;
    ::nodeforeignscan::exec_foreign_scan(&mut fs.state, fs.outer.as_deref_mut(), estate)
}

#[inline(never)]
pub(crate) fn cte_scan_arm<'mcx>(
    cs: &mut PgBox<'mcx, ::nodectescan::CteScanState<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    ::nodectescan::exec_cte_scan(cs, estate)
}

#[inline(never)]
pub(crate) fn index_scan_arm<'mcx>(
    is: &mut ::nodeindexscan::IndexScanState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    ::nodeindexscan::exec_index_scan(is, estate)
}

#[inline(never)]
pub(crate) fn tid_scan_arm<'mcx>(
    ts: &mut ::nodetidscan::TidScanState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    ::nodetidscan::exec_tid_scan(ts, estate)
}

#[inline(never)]
pub(crate) fn tid_range_scan_arm<'mcx>(
    ts: &mut ::nodetidrangescan::TidRangeScanState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    ::nodetidrangescan::exec_tid_range_scan(ts, estate)
}

#[inline(never)]
pub(crate) fn index_only_scan_arm<'mcx>(
    ios: &mut ::nodeindexonlyscan::IndexOnlyScanState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    ::nodeindexonlyscan::exec_index_only_scan(ios, estate)
}

#[inline(never)]
pub(crate) fn agg_arm<'mcx>(
    aps: &mut PgBox<'mcx, AggPlanState<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let aps = &mut **aps;
    let AggPlanState { agg, outer, .. } = aps;
    ::nodeagg::exec_agg(agg, estate, |e| exec_proc_node(outer, e))
}

#[inline(never)]
pub(crate) fn window_agg_arm<'mcx>(
    w: &mut PgBox<'mcx, WindowAggNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let w = &mut **w;
    let outer = &mut w.outer;
    ::nodewindowagg::exec_window_agg(&mut w.state, estate, |e| exec_proc_node(outer, e))
}

#[inline(never)]
pub(crate) fn sort_arm<'mcx>(s: &mut SortNode<'mcx>, estate: &mut EStateData<'mcx>) -> ProcResult {
    let SortNode {
        state,
        outer,
        outer_desc,
        ..
    } = s;
    let outer_desc = outer_desc.as_ref().expect("Sort already ended").clone();
    ::nodesort::exec_sort(state, estate, outer_desc, |es| exec_proc_node(outer, es))
}

#[inline(never)]
pub(crate) fn incremental_sort_arm<'mcx>(
    s: &mut PgBox<'mcx, IncrementalSortNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let s = &mut **s;
    let outer = &mut s.outer;
    ::nodeincrementalsort::exec_incremental_sort(&mut s.state, estate, |es| {
        exec_proc_node(outer, es)
    })
}

#[inline(never)]
pub(crate) fn material_arm<'mcx>(
    m: &mut PgBox<'mcx, MaterialNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let m = &mut **m;
    ::nodematerial::exec_material(&mut m.state, &mut *m.outer, estate)
}

#[inline(never)]
pub(crate) fn memoize_arm<'mcx>(
    m: &mut PgBox<'mcx, MemoizeNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let m = &mut **m;
    let plan = m.state.plan.plan.lefttree.expect("Memoize outer plan");
    let mut outer = MemoizeOuter {
        node: &mut m.outer,
        plan,
        chg: &mut m.outer_chg,
    };
    ::nodememoize::exec_memoize(&mut m.state, &mut outer, estate)
}

// pub(crate) fields.
pub(crate) struct MemoizeOuter<'a, 'mcx> {
    pub(crate) node: &'a mut PlanStateNode<'mcx>,
    pub(crate) plan: Node<'mcx>,
    pub(crate) chg: &'a mut ::types_nodes::bitmapset::Bitmapset<'mcx>,
}

impl<'a, 'mcx> ::nodememoize::MemoizeChild<'mcx> for MemoizeOuter<'a, 'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>> {
        if !self.chg.is_empty() {
            let chg = core::mem::replace(self.chg, ::types_nodes::bitmapset::Bitmapset::empty());
            crate::execami::exec_re_scan_with_chg(self.node, self.plan, estate, &chg)?;
        }
        exec_proc_node(self.node, estate)
    }
}

#[inline(never)]
pub(crate) fn unique_arm<'mcx>(
    u: &mut PgBox<'mcx, UniqueNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let u = &mut **u;
    let outer = &mut u.outer;
    ::nodeunique::exec_unique(&mut u.state, estate, |e| exec_proc_node(outer, e))
}

#[inline(never)]
pub(crate) fn group_arm<'mcx>(
    g: &mut PgBox<'mcx, GroupNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let g = &mut **g;
    let outer = &mut g.outer;
    ::nodegroup::exec_group(&mut g.state, estate, |e| exec_proc_node(outer, e))
}

#[inline(never)]
pub(crate) fn limit_arm<'mcx>(
    l: &mut LimitNode<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let LimitNode { state, outer } = l;
    ::nodelimit::exec_limit(state, &mut **outer, estate)
}

#[inline(never)]
pub(crate) fn lockrows_arm<'mcx>(
    l: &mut PgBox<'mcx, LockRowsNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let LockRowsNode { state, outer, epq } = &mut **l;
    let slot =
        ::nodelockrows::exec_lock_rows(state, &mut **outer, estate, |subs, e, inputslot| {
            crate::epq::eval_plan_qual(epq, subs, e, inputslot)
        })?;
    if slot.is_none() {
        // C ExecLockRows (nodeLockRows.c:61-66): outer plan exhausted —
        // "Release any resources held by EPQ mechanism before exiting"
        // (EvalPlanQualEnd), then return NULL. The owner-held EpqState lives
        // here, not in the nodelockrows crate, so the EOF arm sits with it;
        // a later rescan that rechecks again re-runs EvalPlanQualStart.
        crate::epq::eval_plan_qual_end(epq, &mut state.epq_subs, estate)?;
    }
    Ok(slot)
}

#[inline(never)]
pub(crate) fn modify_table_arm<'mcx>(
    m: &mut PgBox<'mcx, crate::modify::ModifyNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    crate::modify::next(m, estate)
}

#[inline(never)]
pub(crate) fn bitmap_heap_scan_arm<'mcx>(
    b: &mut PgBox<'mcx, BitmapHeapPlanState<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let b = &mut **b;
    // C builds the bitmap inside BitmapHeapNext, which ExecScan never calls
    // while the EPQ recheck substitutes the test tuple (nodeBitmapHeapscan.c:216).
    if !b.scan.initialized && !::execscan::epq_substitutes(estate, b.scan.ss.scanrelid) {
        bitmap_table_scan_setup_dispatch(b, estate)?;
    }
    ::nodebitmapheapscan::exec_bitmap_heap_scan(&mut b.scan, estate)
}

// BitmapTableScanSetup's MultiExec leg (nodeBitmapHeapscan.c).
pub(crate) fn bitmap_table_scan_setup_dispatch<'mcx>(
    b: &mut BitmapHeapPlanState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    let tbm = multi_exec_bitmap_node(&mut b.bitmapqual, estate)?;
    ::nodebitmapheapscan::bitmap_table_scan_setup(&mut b.scan, estate, tbm)
}

#[inline(never)]
pub(crate) fn subquery_scan_arm<'mcx>(
    s: &mut PgBox<'mcx, SubqueryScanNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    ::execscan::exec_scan(&mut **s, estate)
}

#[inline(never)]
pub(crate) fn set_op_arm<'mcx>(
    s: &mut PgBox<'mcx, SetOpNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let SetOpNode {
        state,
        outer,
        inner,
        outer_chg,
        inner_chg,
    } = &mut **s;
    let outer_plan = state.plan.plan.lefttree.expect("SetOp outer plan");
    let inner_plan = state.plan.plan.righttree.expect("SetOp inner plan");
    ::nodesetop::exec_set_op(
        state,
        estate,
        |e| {
            if !outer_chg.is_empty() {
                let chg =
                    core::mem::replace(outer_chg, ::types_nodes::bitmapset::Bitmapset::empty());
                crate::execami::exec_re_scan_with_chg(outer, outer_plan, e, &chg)?;
            }
            exec_proc_node(outer, e)
        },
        |e| {
            if !inner_chg.is_empty() {
                let chg =
                    core::mem::replace(inner_chg, ::types_nodes::bitmapset::Bitmapset::empty());
                crate::execami::exec_re_scan_with_chg(inner, inner_plan, e, &chg)?;
            }
            exec_proc_node(inner, e)
        },
    )
}

#[inline(never)]
pub(crate) fn recursive_union_arm<'mcx>(
    ru: &mut PgBox<'mcx, RecursiveUnionNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let RecursiveUnionNode {
        state,
        outer,
        inner,
    } = &mut **ru;
    ::noderecursiveunion::exec_recursive_union(state, outer, inner, estate)
}

#[inline(never)]
pub(crate) fn work_table_scan_arm<'mcx>(
    wts: &mut PgBox<'mcx, ::nodeworktablescan::WorkTableScanState<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    ::nodeworktablescan::exec_work_table_scan(wts, estate)
}

#[inline(never)]
pub(crate) fn named_tuplestore_scan_arm<'mcx>(
    nts: &mut PgBox<'mcx, ::nodenamedtuplestorescan::NamedTuplestoreScanState<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    ::nodenamedtuplestorescan::exec_named_tuplestore_scan(nts, estate)
}

#[inline(never)]
pub(crate) fn nest_loop_arm<'mcx>(
    nl: &mut NestLoopNode<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let NestLoopNode {
        state,
        outer,
        inner,
        ..
    } = nl;
    ::nodenestloop::exec_nest_loop(state, &mut **outer, &mut **inner, estate)
}

#[inline(never)]
pub(crate) fn hash_join_arm<'mcx>(
    hj: &mut PgBox<'mcx, HashJoinNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let hj = &mut **hj;
    let HashJoinNode { state, outer, hash } = hj;
    let HashSubNode {
        state: hstate,
        child,
    } = &mut **hash;
    ::nodehashjoin::exec_hash_join(state, &mut **outer, hstate, &mut **child, estate)
}

#[inline(never)]
pub(crate) fn merge_join_arm<'mcx>(
    mj: &mut PgBox<'mcx, MergeJoinNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> ProcResult {
    let mj = &mut **mj;
    let MergeJoinNode {
        state,
        outer,
        inner,
        ..
    } = mj;
    ::nodemergejoin::exec_merge_join(state, &mut **outer, &mut **inner, estate)
}

/// `ExecProcNodeInstr` (execProcnode.c). Cold-outlined so the uninstrumented
/// dispatch keeps its codegen (zc slope: +18.7 instr/iter as an inline arm,
/// parity like this).
#[cold]
#[inline(never)]
pub(crate) fn no_exec_proc_node_convention(node: &str) -> Box<PgError> {
    Box::new(PgError::error(format!(
        "{node} node does not support ExecProcNode call convention"
    )))
}

pub(crate) fn exec_proc_node_instr<'mcx>(
    w: &mut PgBox<'mcx, InstrumentedNode<'mcx>>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    let w = &mut **w;
    let idx = w.instr_idx as usize;
    ::instrument::instr_start_node(&mut estate.es_instrumentation[idx]);
    let result = exec_proc_node(&mut w.inner, estate)?;
    let n_tuples = if result.is_some() { 1.0 } else { 0.0 };
    ::instrument::instr_stop_node(&mut estate.es_instrumentation[idx], n_tuples);
    Ok(result)
}
