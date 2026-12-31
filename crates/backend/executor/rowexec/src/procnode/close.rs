//! ExecEndNode, ExecShutdownNode and ExecSetTupleBound (execProcnode.c).

use super::*;

pub(crate) fn end_base(ps: &mut PlanStateBase<'_>) {
    ps.ps_ResultTupleDesc = None;
    ps.ps_ProjInfo = None;
    ps.qual = None;
}

pub(crate) fn end_scan(ss: &mut ::execscan::ScanState<'_>) {
    ss.qual = None;
    ss.ps_ProjInfo = None;
    ss.ss_currentScanDesc = None;
    ss.ss_currentRelation = None;
}

// Census-exempt owners the per-node end fns don't reach; releasing them here
// is the free_forget precondition (Drop stays the abort path).
pub(crate) fn release_owned(node: &mut PlanStateNode<'_>) {
    match node {
        PlanStateNode::Instrumented(_) => {}
        PlanStateNode::Result(rs) => {
            end_base(&mut rs.ps);
            rs.resconstantqual = None;
        }
        PlanStateNode::ProjectSet(ps) => {
            end_base(&mut ps.ps);
            crate::nodeprojectset::release_project_set(ps);
        }
        PlanStateNode::SeqScan(ss) => {
            end_scan(&mut ss.ss);
        }
        PlanStateNode::SampleScan(ss) => end_scan(&mut ss.ss),
        PlanStateNode::FunctionScan(fs) => end_scan(&mut fs.ss),
        PlanStateNode::ValuesScan(vs) => {
            ::nodevaluesscan::exec_end_values_scan(vs);
            end_scan(&mut vs.ss)
        }
        PlanStateNode::ForeignScan(fs) => {
            fs.state.fdw_state = None;
            end_scan(&mut fs.state.ss)
        }
        PlanStateNode::TableFuncScan(ts) => end_scan(&mut ts.ss),
        PlanStateNode::CteScan(cs) => end_scan(&mut cs.ss),
        PlanStateNode::WorkTableScan(wts) => end_scan(&mut wts.ss),
        PlanStateNode::NamedTuplestoreScan(nts) => end_scan(&mut nts.ss),
        PlanStateNode::IndexScan(is) => end_scan(&mut is.ss),
        PlanStateNode::TidScan(ts) => end_scan(&mut ts.ss),
        PlanStateNode::TidRangeScan(ts) => end_scan(&mut ts.ss),
        PlanStateNode::IndexOnlyScan(ios) => end_scan(&mut ios.ss),
        PlanStateNode::BitmapHeapScan(b) => end_scan(&mut b.scan.ss),
        PlanStateNode::Sort(s) => s.outer_desc = None,
        PlanStateNode::SubqueryScan(s) => end_scan(&mut s.ss),
        PlanStateNode::Gather(g) => {
            end_base(&mut g.state.ps);
        }
        PlanStateNode::HashJoin(_) => {}
        PlanStateNode::Agg(_)
        | PlanStateNode::LockRows(_)
        | PlanStateNode::ModifyTable(_)
        | PlanStateNode::Append(_)
        | PlanStateNode::MergeAppend(_)
        | PlanStateNode::SetOp(_)
        | PlanStateNode::RecursiveUnion(_)
        | PlanStateNode::IncrementalSort(_)
        | PlanStateNode::BitmapIndexScan(_)
        | PlanStateNode::BitmapAnd(_)
        | PlanStateNode::BitmapOr(_)
        | PlanStateNode::NestLoop(_)
        | PlanStateNode::MergeJoin(_)
        | PlanStateNode::WindowAgg(_)
        | PlanStateNode::Material(_)
        | PlanStateNode::Memoize(_)
        | PlanStateNode::Unique(_)
        | PlanStateNode::Group(_)
        | PlanStateNode::Limit(_) => {}
    }
}

/// `ExecEndNode` (execProcnode.c).
pub fn exec_end_node<'mcx>(
    node: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    exec_end_node_inner(node, estate)?;
    release_owned(node);
    Ok(())
}

pub(crate) fn exec_end_node_inner<'mcx>(
    node: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    // C execProcnode.c:575 (ExecEndNode).
    stack_depth_core::check_stack_depth()?;
    match node {
        PlanStateNode::Instrumented(w) => exec_end_node(&mut w.inner, estate),
        PlanStateNode::Result(rs) => exec_end_result(rs, estate),
        PlanStateNode::ProjectSet(ps) => exec_end_project_set(ps, estate),
        PlanStateNode::SeqScan(ss) => ::nodeseqscan::exec_end_seq_scan(ss),
        PlanStateNode::SampleScan(ss) => ::nodesamplescan::exec_end_sample_scan(ss),
        PlanStateNode::FunctionScan(fs) => {
            ::nodefunctionscan::exec_end_function_scan(fs);
            Ok(())
        }
        PlanStateNode::ValuesScan(vs) => {
            ::nodevaluesscan::exec_end_values_scan(vs);
            Ok(())
        }
        PlanStateNode::ForeignScan(fs) => {
            let fs = &mut **fs;
            ::nodeforeignscan::exec_end_foreign_scan(&mut fs.state, estate)?;
            // Shut down any outer plan (nodeForeignscan.c:312).
            match fs.outer.as_deref_mut() {
                Some(o) => exec_end_node(o, estate),
                None => Ok(()),
            }
        }
        PlanStateNode::TableFuncScan(ts) => {
            ::nodetablefuncscan::exec_end_table_func_scan(ts);
            Ok(())
        }
        PlanStateNode::CteScan(cs) => {
            ::nodectescan::exec_end_cte_scan(cs, estate);
            Ok(())
        }
        PlanStateNode::IndexScan(is) => ::nodeindexscan::exec_end_index_scan(is),
        PlanStateNode::TidScan(ts) => ::nodetidscan::exec_end_tid_scan(ts),
        PlanStateNode::TidRangeScan(ts) => ::nodetidrangescan::exec_end_tid_range_scan(ts),
        PlanStateNode::IndexOnlyScan(ios) => ::nodeindexonlyscan::exec_end_index_only_scan(ios),
        PlanStateNode::Agg(aps) => {
            ::nodeagg::exec_end_agg(&mut aps.agg);
            exec_end_node(&mut aps.outer, estate)
        }
        PlanStateNode::WindowAgg(w) => {
            ::nodewindowagg::exec_end_window_agg(&mut w.state);
            exec_end_node(&mut w.outer, estate)
        }
        PlanStateNode::Sort(s) => {
            ::nodesort::exec_end_sort(&mut s.state);
            exec_end_node(&mut s.outer, estate)
        }
        PlanStateNode::IncrementalSort(s) => {
            ::nodeincrementalsort::exec_end_incremental_sort(&mut s.state);
            exec_end_node(&mut s.outer, estate)
        }
        PlanStateNode::Material(m) => {
            ::nodematerial::exec_end_material(&mut m.state);
            exec_end_node(&mut m.outer, estate)
        }
        PlanStateNode::Memoize(m) => {
            ::nodememoize::exec_end_memoize(&mut m.state);
            exec_end_node(&mut m.outer, estate)
        }
        PlanStateNode::Unique(u) => {
            ::nodeunique::exec_end_unique(&mut u.state);
            exec_end_node(&mut u.outer, estate)
        }
        PlanStateNode::Group(g) => {
            ::nodegroup::exec_end_group(&mut g.state);
            exec_end_node(&mut g.outer, estate)
        }
        PlanStateNode::Limit(l) => {
            ::nodelimit::exec_end_limit(&mut l.state);
            exec_end_node(&mut l.outer, estate)
        }
        // C ExecEndLockRows: EvalPlanQualEnd + child.
        PlanStateNode::LockRows(l) => {
            let l = &mut **l;
            crate::epq::eval_plan_qual_end(&mut l.epq, &mut l.state.epq_subs, estate)?;
            exec_end_node(&mut l.outer, estate)
        }
        PlanStateNode::ModifyTable(m) => crate::modify::end(m, estate),
        PlanStateNode::BitmapHeapScan(b) => {
            let b = &mut **b;
            exec_end_node(&mut b.bitmapqual, estate)?;
            ::nodebitmapheapscan::exec_end_bitmap_heap_scan(&mut b.scan)
        }
        PlanStateNode::BitmapIndexScan(biss) => {
            ::nodebitmapindexscan::exec_end_bitmap_index_scan(biss)
        }
        PlanStateNode::BitmapAnd(bc) | PlanStateNode::BitmapOr(bc) => {
            for sub in bc.substates.iter_mut() {
                exec_end_node(sub, estate)?;
            }
            Ok(())
        }
        PlanStateNode::Append(a) => {
            let a = &mut **a;
            ::nodeappend::exec_end_append(&mut a.state);
            for sub in a.substates.iter_mut() {
                exec_end_node(sub, estate)?;
            }
            Ok(())
        }
        PlanStateNode::MergeAppend(m) => {
            let m = &mut **m;
            ::nodemergeappend::exec_end_merge_append(&mut m.state);
            for sub in m.substates.iter_mut() {
                exec_end_node(sub, estate)?;
            }
            Ok(())
        }
        PlanStateNode::SubqueryScan(s) => exec_end_node(&mut s.subplan, estate),
        // C ExecEndGather: end child first, then shutdown (workers + context).
        PlanStateNode::Gather(g) => {
            let g = &mut **g;
            exec_end_node(&mut g.outer, estate)
        }
        PlanStateNode::WorkTableScan(_) => Ok(()),
        // C frees the exec state only; the tuplestore stays with its
        // registrant (the trigger side owns reldata).
        PlanStateNode::NamedTuplestoreScan(_) => Ok(()),
        PlanStateNode::RecursiveUnion(ru) => {
            let ru = &mut **ru;
            ::noderecursiveunion::exec_end_recursive_union(&mut ru.state, estate);
            exec_end_node(&mut ru.outer, estate)?;
            exec_end_node(&mut ru.inner, estate)
        }
        PlanStateNode::SetOp(s) => {
            let s = &mut **s;
            ::nodesetop::exec_end_set_op(&mut s.state);
            exec_end_node(&mut s.outer, estate)?;
            exec_end_node(&mut s.inner, estate)
        }
        PlanStateNode::NestLoop(nl) => {
            ::nodenestloop::exec_end_nest_loop(&mut nl.state);
            exec_end_node(&mut nl.outer, estate)?;
            exec_end_node(&mut nl.inner, estate)
        }
        PlanStateNode::HashJoin(hj) => {
            let hj = &mut **hj;
            ::nodehashjoin::exec_end_hash_join(&mut hj.state, &mut hj.hash.state, estate)?;
            exec_end_node(&mut hj.outer, estate)?;
            exec_end_node(&mut hj.hash.child, estate)
        }
        PlanStateNode::MergeJoin(mj) => {
            let mj = &mut **mj;
            ::nodemergejoin::exec_end_merge_join(&mut mj.state);
            exec_end_node(&mut mj.inner, estate)?;
            exec_end_node(&mut mj.outer, estate)
        }
    }
}

/// `ExecShutdownNode` (execProcnode.c). PgResult because the Gather arms wait
/// on workers, whose errors rethrow here (C ereports out of ExecParallelFinish);
/// only the Gather arms can Err, so the caller's ? arm stays predicted-cold.
#[inline]
pub fn exec_shutdown_node<'mcx>(
    node: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    // C execProcnode.c:783 (ExecShutdownNode_walker).
    stack_depth_core::check_stack_depth()?;
    match node {
        // C execProcnode.c:795-810: a node whose instrumentation is running brackets its subtree
        // shutdown in InstrStartNode/InstrStopNode(0), so what the shutdown itself accounts for.
        PlanStateNode::Instrumented(w) => {
            let idx = w.instr_idx as usize;
            let running = estate.es_instrumentation[idx].running;
            if running {
                ::instrument::instr_start_node(&mut estate.es_instrumentation[idx]);
            }
            // planstate_tree_walker visits the node's initPlan SubPlanStates
            // first (execProcnode.c:798), inside this window.
            let mut r = Ok(());
            for i in 0..w.init_plan_ids.len() {
                let Some(cell) = estate
                    .es_subplanstates
                    .get((w.init_plan_ids[i] - 1) as usize)
                    .copied()
                else {
                    continue;
                };
                // SAFETY: init_plan created this arena cell; an initplan is
                // never mid-run when its owner shuts down (take-out protocol
                // leaves None otherwise).
                let slot = unsafe { &mut *cell.0.cast::<Option<PlanStateNode<'mcx>>>().as_ptr() };
                if let Some(mut ps) = slot.take() {
                    r = exec_shutdown_node(&mut ps, estate);
                    *slot = Some(ps);
                    if r.is_err() {
                        break;
                    }
                }
            }
            let r = r.and_then(|()| exec_shutdown_node(&mut w.inner, estate));
            if running {
                ::instrument::instr_stop_node(&mut estate.es_instrumentation[idx], 0.0);
            }
            r
        }
        PlanStateNode::Result(rs) => {
            if let Some(outer) = rs.outer.as_deref_mut() {
                exec_shutdown_node(outer, estate)?;
            }
            Ok(())
        }
        PlanStateNode::ProjectSet(ps) => exec_shutdown_node(&mut ps.outer, estate),
        PlanStateNode::ForeignScan(fs) => match fs.outer.as_deref_mut() {
            Some(o) => exec_shutdown_node(o, estate),
            None => Ok(()),
        },
        PlanStateNode::SeqScan(_)
        | PlanStateNode::SampleScan(_)
        | PlanStateNode::FunctionScan(_)
        | PlanStateNode::TableFuncScan(_)
        | PlanStateNode::ValuesScan(_)
        | PlanStateNode::CteScan(_)
        | PlanStateNode::WorkTableScan(_)
        | PlanStateNode::NamedTuplestoreScan(_)
        | PlanStateNode::IndexScan(_)
        | PlanStateNode::TidScan(_)
        | PlanStateNode::TidRangeScan(_)
        | PlanStateNode::IndexOnlyScan(_)
        | PlanStateNode::BitmapIndexScan(_) => Ok(()),
        PlanStateNode::RecursiveUnion(ru) => {
            let ru = &mut **ru;
            exec_shutdown_node(&mut ru.outer, estate)?;
            exec_shutdown_node(&mut ru.inner, estate)
        }
        PlanStateNode::Agg(aps) => exec_shutdown_node(&mut aps.outer, estate),
        PlanStateNode::WindowAgg(w) => exec_shutdown_node(&mut w.outer, estate),
        PlanStateNode::Sort(s) => exec_shutdown_node(&mut s.outer, estate),
        PlanStateNode::IncrementalSort(s) => exec_shutdown_node(&mut s.outer, estate),
        PlanStateNode::Material(m) => exec_shutdown_node(&mut m.outer, estate),
        PlanStateNode::Memoize(m) => exec_shutdown_node(&mut m.outer, estate),
        PlanStateNode::Unique(u) => exec_shutdown_node(&mut u.outer, estate),
        PlanStateNode::Group(g) => exec_shutdown_node(&mut g.outer, estate),
        PlanStateNode::Limit(l) => exec_shutdown_node(&mut l.outer, estate),
        PlanStateNode::LockRows(l) => exec_shutdown_node(&mut l.outer, estate),
        PlanStateNode::ModifyTable(m) => exec_shutdown_node(&mut m.subplan, estate),
        PlanStateNode::BitmapHeapScan(b) => exec_shutdown_node(&mut b.bitmapqual, estate),
        PlanStateNode::BitmapAnd(bc) | PlanStateNode::BitmapOr(bc) => {
            for sub in bc.substates.iter_mut() {
                exec_shutdown_node(sub, estate)?;
            }
            Ok(())
        }
        PlanStateNode::Append(a) => {
            for sub in a.substates.iter_mut() {
                exec_shutdown_node(sub, estate)?;
            }
            Ok(())
        }
        PlanStateNode::MergeAppend(m) => {
            for sub in m.substates.iter_mut() {
                exec_shutdown_node(sub, estate)?;
            }
            Ok(())
        }
        PlanStateNode::SubqueryScan(s) => exec_shutdown_node(&mut s.subplan, estate),
        PlanStateNode::SetOp(s) => {
            let s = &mut **s;
            exec_shutdown_node(&mut s.outer, estate)?;
            exec_shutdown_node(&mut s.inner, estate)
        }
        PlanStateNode::NestLoop(nl) => {
            exec_shutdown_node(&mut nl.outer, estate)?;
            exec_shutdown_node(&mut nl.inner, estate)
        }
        // ExecShutdownHash: hand the table's instrumentation to the estate (C:
        // HashState.hinstrument) before EXPLAIN reads it.
        PlanStateNode::HashJoin(hj) => {
            let hj = &mut **hj;
            exec_shutdown_node(&mut hj.outer, estate)?;
            exec_shutdown_node(&mut hj.hash.child, estate)?;
            ::nodehashjoin::exec_shutdown_hash_join(&hj.state, &mut hj.hash.state, estate)
        }
        PlanStateNode::MergeJoin(mj) => {
            exec_shutdown_node(&mut mj.outer, estate)?;
            exec_shutdown_node(&mut mj.inner, estate)
        }
        // ExecShutdownGather/GatherMerge: reap workers so instrumentation is final before EXPLAIN
        // reads it.
        PlanStateNode::Gather(g) => {
            let g = &mut **g;
            exec_shutdown_node(&mut g.outer, estate)
        }
    }
}

/// `ExecSetTupleBound` (execProcnode.c): Sort gets the bound; Result, Append
/// members, and qual-less SubqueryScan pass it through; every other ported
/// variant is C's silent no-op fall-through (Agg included).
pub fn exec_set_tuple_bound<'mcx>(tuples_needed: i64, node: &mut PlanStateNode<'mcx>) {
    match node {
        PlanStateNode::Instrumented(w) => exec_set_tuple_bound(tuples_needed, &mut w.inner),
        PlanStateNode::Sort(s) => ::nodesort::sort_set_tuple_bound(&mut s.state, tuples_needed),
        PlanStateNode::IncrementalSort(s) => {
            ::nodeincrementalsort::incremental_sort_set_tuple_bound(&mut s.state, tuples_needed)
        }
        PlanStateNode::Result(rs) => {
            if let Some(outer) = rs.outer.as_deref_mut() {
                exec_set_tuple_bound(tuples_needed, outer);
            }
        }
        PlanStateNode::Append(a) => {
            for sub in a.substates.iter_mut() {
                exec_set_tuple_bound(tuples_needed, sub);
            }
        }
        PlanStateNode::MergeAppend(m) => {
            for sub in m.substates.iter_mut() {
                exec_set_tuple_bound(tuples_needed, sub);
            }
        }
        PlanStateNode::SubqueryScan(s) => {
            let s = &mut **s;
            if s.ss.qual.is_none() {
                exec_set_tuple_bound(tuples_needed, &mut s.subplan);
            }
        }
        // C remembers the bound for the workers AND bounds the leader's copy.
        PlanStateNode::Gather(g) => {
            let g = &mut **g;
            exec_set_tuple_bound(tuples_needed, &mut g.outer);
        }
        _ => {}
    }
}
