mod rescan_params;
pub use rescan_params::*;

use ::executils::EStateData;
use ::types_error::{PgError, PgResult};
use ::types_nodes::node_tree::Node;
use ::types_nodes::NodeTag;

use crate::noderesult::ResultState;
use crate::procnode::PlanStateNode;

/// `ExecReScan` (execAmi.c).
pub fn exec_re_scan<'mcx>(
    node: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    if let Some(id) = node.ps_expr_context() {
        estate.ecxt_mut(id).rescan();
    }
    match node {
        // C ExecReScan's InstrEndLoop: close the finished cycle, then the
        // recursion runs inner's ecxt reset + node rescan.
        PlanStateNode::Instrumented(w) => {
            ::instrument::instr_end_loop(&mut estate.es_instrumentation[w.instr_idx as usize]);
            exec_re_scan(&mut w.inner, estate)
        }
        PlanStateNode::Result(rs) => exec_re_scan_result(rs, estate),
        // ExecReScanProjectSet.
        PlanStateNode::ProjectSet(ps) => {
            crate::nodeprojectset::exec_re_scan_project_set_local(ps)?;
            exec_re_scan(&mut ps.outer, estate)
        }
        PlanStateNode::SeqScan(ss) => ::nodeseqscan::exec_rescan_seq_scan(ss, estate),
        PlanStateNode::SampleScan(ss) => ::nodesamplescan::exec_rescan_sample_scan(ss, estate),
        PlanStateNode::FunctionScan(fs) => {
            ::nodefunctionscan::exec_rescan_function_scan(fs, estate)
        }
        PlanStateNode::ValuesScan(vs) => ::nodevaluesscan::exec_rescan_values_scan(vs, estate),
        PlanStateNode::ForeignScan(fs) => {
            let fs = &mut **fs;
            ::nodeforeignscan::exec_rescan_foreign_scan(
                &mut fs.state,
                fs.outer.as_deref_mut(),
                estate,
                false,
            )
        }
        PlanStateNode::TableFuncScan(ts) => {
            ::nodetablefuncscan::exec_rescan_table_func_scan(ts, estate)
        }
        PlanStateNode::CteScan(cs) => ::nodectescan::exec_rescan_cte_scan(cs, estate),
        PlanStateNode::WorkTableScan(wts) => {
            ::nodeworktablescan::exec_rescan_work_table_scan(wts, estate)
        }
        PlanStateNode::NamedTuplestoreScan(nts) => {
            ::nodenamedtuplestorescan::exec_rescan_named_tuplestore_scan(nts, estate)
        }
        // The inner term takes C's chgParam={wtParam} deferred rescan, eagerly.
        PlanStateNode::RecursiveUnion(ru) => {
            let ru = &mut **ru;
            ::noderecursiveunion::exec_rescan_recursive_union(&mut ru.state, estate);
            exec_re_scan(&mut ru.outer, estate)?;
            exec_re_scan_with_chg(&mut ru.inner, ru.state.inner_plan, estate, &ru.state.wt_chg)
        }
        PlanStateNode::IndexScan(is) => ::nodeindexscan::exec_rescan_index_scan(is, estate),
        PlanStateNode::TidScan(ts) => ::nodetidscan::exec_rescan_tid_scan(ts, estate),
        PlanStateNode::TidRangeScan(ts) => {
            ::nodetidrangescan::exec_rescan_tid_range_scan(ts, estate)
        }
        PlanStateNode::IndexOnlyScan(ios) => {
            ::nodeindexonlyscan::exec_rescan_index_only_scan(ios, estate)
        }
        // ExecReScanAgg.
        PlanStateNode::Agg(aps) => {
            if ::nodeagg::exec_rescan_agg(&mut aps.agg, estate) {
                exec_re_scan(&mut aps.outer, estate)?;
            }
            Ok(())
        }
        // ExecReScanWindowAgg.
        PlanStateNode::WindowAgg(w) => {
            ::nodewindowagg::exec_rescan_window_agg(&mut w.state, estate);
            exec_re_scan(&mut w.outer, estate)
        }
        PlanStateNode::Material(m) => {
            let m = &mut **m;
            if ::nodematerial::exec_rescan_material(&mut m.state, estate)? {
                exec_re_scan(&mut m.outer, estate)?;
            }
            Ok(())
        }
        // ExecReScanMemoize: while outer_chg (C outerPlan->chgParam) is pending, the child rescan
        // stays deferred to the next pull and the purge test runs on the accumulated set.
        PlanStateNode::Memoize(m) => {
            let m = &mut **m;
            ::nodememoize::exec_rescan_memoize(&mut m.state);
            if m.outer_chg.is_empty() {
                exec_re_scan(&mut m.outer, estate)?;
            } else if m
                .outer_chg
                .nonempty_difference(::nodememoize::keyparamids(&m.state))
            {
                ::nodememoize::exec_rescan_memoize_purge(&mut m.state);
            }
            Ok(())
        }
        // ExecReScanSort.
        PlanStateNode::Sort(s) => {
            if ::nodesort::exec_rescan_sort(&mut s.state, estate)? {
                exec_re_scan(&mut s.outer, estate)?;
            }
            Ok(())
        }
        // ExecReScanIncrementalSort.
        PlanStateNode::IncrementalSort(s) => {
            let s = &mut **s;
            ::nodeincrementalsort::exec_rescan_incremental_sort(&mut s.state, estate)?;
            exec_re_scan(&mut s.outer, estate)
        }
        // ExecReScanUnique.
        PlanStateNode::Unique(u) => {
            ::nodeunique::exec_rescan_unique(&mut u.state, estate);
            exec_re_scan(&mut u.outer, estate)
        }
        // ExecReScanGroup.
        PlanStateNode::Group(g) => {
            ::nodegroup::exec_rescan_group(&mut g.state, estate);
            exec_re_scan(&mut g.outer, estate)
        }
        PlanStateNode::Limit(l) => {
            let crate::procnode::LimitNode { state, outer } = l;
            ::nodelimit::exec_rescan_limit(state, &mut **outer, estate)?;
            exec_re_scan(outer, estate)
        }
        // ExecReScanLockRows.
        PlanStateNode::LockRows(l) => exec_re_scan(&mut l.outer, estate),
        PlanStateNode::ModifyTable(_) => Err(modify_table_rescan_error()),
        // ExecReScanBitmapHeapScan.
        PlanStateNode::BitmapHeapScan(b) => {
            let b = &mut **b;
            ::nodebitmapheapscan::exec_rescan_bitmap_heap_scan(&mut b.scan, estate)?;
            exec_re_scan(&mut b.bitmapqual, estate)
        }
        PlanStateNode::BitmapIndexScan(biss) => {
            ::nodebitmapindexscan::exec_rescan_bitmap_index_scan(biss, estate)
        }
        PlanStateNode::BitmapAnd(bc) | PlanStateNode::BitmapOr(bc) => {
            for sub in bc.substates.iter_mut() {
                exec_re_scan(sub, estate)?;
            }
            Ok(())
        }
        // ExecReScanNestLoop.
        PlanStateNode::NestLoop(nl) => {
            exec_re_scan(&mut nl.outer, estate)?;
            ::nodenestloop::exec_rescan_nest_loop(&mut nl.state);
            Ok(())
        }
        // ExecReScanHashJoin.
        PlanStateNode::HashJoin(hj) => {
            let hj = &mut **hj;
            // An EPQ recheck swaps the target rel's test tuple under the built hash.
            if estate.es_epq_active {
                ::nodehashjoin::exec_rescan_hash_join_chg(
                    &mut hj.state,
                    &mut hj.hash.state,
                    estate,
                )?;
                exec_re_scan(&mut hj.hash.child, estate)?;
                exec_re_scan(&mut hj.outer, estate)?;
                return Ok(());
            }
            let inner =
                ::nodehashjoin::exec_rescan_hash_join(&mut hj.state, &mut hj.hash.state, estate)?;
            if inner == ::nodehashjoin::RescanInner::Rescan {
                exec_re_scan(&mut hj.hash.child, estate)?;
            }
            exec_re_scan(&mut hj.outer, estate)?;
            Ok(())
        }
        // ExecReScanMergeJoin.
        PlanStateNode::MergeJoin(mj) => {
            let mj = &mut **mj;
            exec_re_scan(&mut mj.outer, estate)?;
            exec_re_scan(&mut mj.inner, estate)?;
            ::nodemergejoin::exec_rescan_merge_join(&mut mj.state, estate);
            Ok(())
        }
        // ExecReScanAppend: every subplan rescanned (chgParam always NULL).
        PlanStateNode::Append(a) => {
            let a = &mut **a;
            // Async requests are reset (drained) before the subplans rescan.
            let append_plan: &'mcx types_nodes::plannodes::Append<'mcx> = a.state.plan;
            ::nodeappend::exec_rescan_append(
                &mut a.state,
                estate,
                &mut crate::procnode::AppendChildrenDriver {
                    substates: &mut a.substates,
                    pending_chg: &mut a.pending_chg,
                    subplan_origin: &a.subplan_origin,
                    subplans: &append_plan.appendplans,
                },
            )?;
            for sub in a.substates.iter_mut() {
                exec_re_scan(sub, estate)?;
            }
            Ok(())
        }
        // ExecReScanMergeAppend: every subplan rescanned (chgParam always NULL).
        PlanStateNode::MergeAppend(m) => {
            let m = &mut **m;
            for sub in m.substates.iter_mut() {
                exec_re_scan(sub, estate)?;
            }
            ::nodemergeappend::exec_rescan_merge_append(&mut m.state);
            Ok(())
        }
        // ExecReScanSubqueryScan: subplan rescanned (chgParam always NULL).
        PlanStateNode::SubqueryScan(s) => {
            let s = &mut **s;
            ::execscan::exec_scan_rescan(&mut s.ss, estate);
            exec_re_scan(&mut s.subplan, estate)
        }
        // ExecReScanSetOp: hashed re-walks the table; sorted re-reads both.
        PlanStateNode::SetOp(s) => {
            let s = &mut **s;
            if ::nodesetop::exec_rescan_set_op(&mut s.state, estate) {
                exec_re_scan(&mut s.outer, estate)?;
                exec_re_scan(&mut s.inner, estate)?;
            }
            Ok(())
        }
        PlanStateNode::Gather(g) => exec_re_scan(&mut g.outer, estate),
        // execAmi.c:142 -> ExecReScanModifyTable (nodeModifyTable.c:5322):
        // elog(ERROR, "ExecReScanModifyTable is not implemented").
    }
}

/// `ExecMarkPos` (execAmi.c): remember `node`'s current scan position.
fn epq_markrestore_noop(estate: &EStateData<'_>, scanrelid: u32, what: &str) -> bool {
    if !estate.es_epq_active {
        return false;
    }
    assert!(scanrelid > 0);
    let subs = estate
        .es_epq
        .as_ref()
        .expect("EPQ active with installed relsubs");
    let idx = (scanrelid - 1) as usize;
    if subs.relsubs_slot[idx].is_some() || subs.relsubs_rowmark[idx].is_some() {
        types_error::elog_assert!(
            subs.relsubs_done[idx],
            "unexpected {what} call in EPQ recheck"
        );
        return true;
    }
    false
}

pub fn exec_mark_pos<'mcx>(
    node: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    match node {
        PlanStateNode::Instrumented(w) => exec_mark_pos(&mut w.inner, estate),
        PlanStateNode::Result(rs) => match rs.outer.as_deref_mut() {
            Some(outer) => exec_mark_pos(outer, estate),
            None => Ok(()),
        },
        PlanStateNode::IndexScan(is) => {
            if epq_markrestore_noop(estate, is.ss.scanrelid, "ExecIndexMarkPos") {
                return Ok(());
            }
            ::nodeindexscan::exec_index_mark_pos(is)
        }
        PlanStateNode::IndexOnlyScan(ios) => {
            if epq_markrestore_noop(estate, ios.ss.scanrelid, "ExecIndexOnlyMarkPos") {
                return Ok(());
            }
            ::nodeindexonlyscan::exec_index_only_mark_pos(ios)
        }
        PlanStateNode::Sort(s) => ::nodesort::exec_sort_mark_pos(&mut s.state),
        PlanStateNode::Material(m) => ::nodematerial::exec_material_mark_pos(&mut m.state),
        _ => Ok(()),
    }
}

/// `ExecRestrPos` (execAmi.c): restore `node` to its last marked position.
pub fn exec_restr_pos<'mcx>(
    node: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    match node {
        PlanStateNode::Instrumented(w) => exec_restr_pos(&mut w.inner, estate),
        PlanStateNode::Result(rs) => match rs.outer.as_deref_mut() {
            Some(outer) => exec_restr_pos(outer, estate),
            None => Err(result_mark_restore_error()),
        },
        PlanStateNode::IndexScan(is) => {
            if epq_markrestore_noop(estate, is.ss.scanrelid, "ExecIndexRestrPos") {
                return Ok(());
            }
            ::nodeindexscan::exec_index_restr_pos(is)
        }
        PlanStateNode::IndexOnlyScan(ios) => {
            if epq_markrestore_noop(estate, ios.ss.scanrelid, "ExecIndexOnlyRestrPos") {
                return Ok(());
            }
            ::nodeindexonlyscan::exec_index_only_restr_pos(ios)
        }
        PlanStateNode::Sort(s) => ::nodesort::exec_sort_restr_pos(&mut s.state),
        PlanStateNode::Material(m) => ::nodematerial::exec_material_restr_pos(&mut m.state),
        _ => Err(unrecognized_node_type(node)),
    }
}

/// `ExecReScanModifyTable`: a WITH query is read through its CteScans, so no plan rescans one.
#[cold]
pub(crate) fn modify_table_rescan_error() -> Box<PgError> {
    Box::new(PgError::error("ExecReScanModifyTable is not implemented"))
}

#[cold]
fn result_mark_restore_error() -> Box<PgError> {
    Box::new(PgError::error("Result nodes do not support mark/restore"))
}

fn planstate_tag(node: &PlanStateNode<'_>) -> NodeTag {
    match node {
        PlanStateNode::Result(_) => NodeTag::T_ResultState,
        PlanStateNode::ProjectSet(_) => NodeTag::T_ProjectSetState,
        PlanStateNode::SeqScan(_) => NodeTag::T_SeqScanState,
        PlanStateNode::SampleScan(_) => NodeTag::T_SampleScanState,
        PlanStateNode::FunctionScan(_) => NodeTag::T_FunctionScanState,
        PlanStateNode::ValuesScan(_) => NodeTag::T_ValuesScanState,
        PlanStateNode::TableFuncScan(_) => NodeTag::T_TableFuncScanState,
        PlanStateNode::CteScan(_) => NodeTag::T_CteScanState,
        PlanStateNode::IndexScan(_) => NodeTag::T_IndexScanState,
        PlanStateNode::TidScan(_) => NodeTag::T_TidScanState,
        PlanStateNode::TidRangeScan(_) => NodeTag::T_TidRangeScanState,
        PlanStateNode::IndexOnlyScan(_) => NodeTag::T_IndexOnlyScanState,
        PlanStateNode::Agg(_) => NodeTag::T_AggState,
        PlanStateNode::Sort(_) => NodeTag::T_SortState,
        PlanStateNode::IncrementalSort(_) => NodeTag::T_IncrementalSortState,
        PlanStateNode::Material(_) => NodeTag::T_MaterialState,
        PlanStateNode::Unique(_) => NodeTag::T_UniqueState,
        PlanStateNode::Group(_) => NodeTag::T_GroupState,
        PlanStateNode::Limit(_) => NodeTag::T_LimitState,
        PlanStateNode::LockRows(_) => NodeTag::T_LockRowsState,
        PlanStateNode::ModifyTable(_) => NodeTag::T_ModifyTableState,
        PlanStateNode::BitmapHeapScan(_) => NodeTag::T_BitmapHeapScanState,
        PlanStateNode::BitmapIndexScan(_) => NodeTag::T_BitmapIndexScanState,
        PlanStateNode::BitmapAnd(_) => NodeTag::T_BitmapAndState,
        PlanStateNode::BitmapOr(_) => NodeTag::T_BitmapOrState,
        PlanStateNode::NestLoop(_) => NodeTag::T_NestLoopState,
        PlanStateNode::HashJoin(_) => NodeTag::T_HashJoinState,
        PlanStateNode::MergeJoin(_) => NodeTag::T_MergeJoinState,
        PlanStateNode::WindowAgg(_) => NodeTag::T_WindowAggState,
        PlanStateNode::Append(_) => NodeTag::T_AppendState,
        PlanStateNode::MergeAppend(_) => NodeTag::T_MergeAppendState,
        PlanStateNode::SubqueryScan(_) => NodeTag::T_SubqueryScanState,
        PlanStateNode::SetOp(_) => NodeTag::T_SetOpState,
        PlanStateNode::Memoize(_) => NodeTag::T_MemoizeState,
        PlanStateNode::RecursiveUnion(_) => NodeTag::T_RecursiveUnionState,
        PlanStateNode::WorkTableScan(_) => NodeTag::T_WorkTableScanState,
        PlanStateNode::NamedTuplestoreScan(_) => NodeTag::T_NamedTuplestoreScanState,
        PlanStateNode::Gather(_) => NodeTag::T_GatherState,
        PlanStateNode::ForeignScan(_) => NodeTag::T_ForeignScanState,
        PlanStateNode::Instrumented(w) => planstate_tag(&w.inner),
    }
}

#[cold]
pub(crate) fn unrecognized_node_type(node: &PlanStateNode<'_>) -> Box<PgError> {
    Box::new(PgError::error(format!(
        "unrecognized node type: {}",
        planstate_tag(node) as u16
    )))
}

/// `ExecReScanResult` (nodeResult.c).
pub fn exec_re_scan_result<'mcx>(
    node: &mut ResultState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    node.rs_done = false;
    node.rs_checkqual = node.resconstantqual.is_some();
    match node.outer.as_deref_mut() {
        Some(outer) => exec_re_scan(outer, estate),
        None => Ok(()),
    }
}
