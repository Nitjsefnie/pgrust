//! ExecReScan of a plan whose parameters changed (execAmi.c, execProcnode.c).

mod initplans;
pub(crate) use initplans::*;

use super::*;

pub fn exec_re_scan_with_chg<'mcx>(
    node: &mut PlanStateNode<'mcx>,
    plan: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    chg: &types_nodes::bitmapset::Bitmapset<'mcx>,
) -> PgResult<()> {
    let base = plan.as_plan().expect("plan-tree node");
    if !chg.overlap(&base.allParam) {
        return exec_re_scan(node, estate);
    }
    exec_re_scan_chg_forced(node, plan, estate, chg)
}

/// The chg arms without the allParam-overlap early-out.
pub(crate) fn exec_re_scan_chg_forced<'mcx>(
    node: &mut PlanStateNode<'mcx>,
    plan: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    chg: &types_nodes::bitmapset::Bitmapset<'mcx>,
) -> PgResult<()> {
    let base = plan.as_plan().expect("plan-tree node");

    // The initplan mark/rescan walk and the hashed-SubPlan stale sweep are
    // outlined cold: this function runs per Memoize probe (200k/q on
    // memoize_lat) and the common shape has no initplans and no SubPlans.
    if base.initPlan.is_nil() {
        return rescan_chg_forced_walk(node, plan, estate, chg);
    }
    let mut scratch = estate
        .es_rescan_chg_scratch
        .pop()
        .unwrap_or(types_nodes::bitmapset::Bitmapset::empty());
    let mut owned = false;
    let r = rescan_mark_initplans(base, estate, chg, &mut scratch, &mut owned).and_then(|()| {
        rescan_chg_forced_walk(node, plan, estate, if owned { &scratch } else { chg })
    });
    estate.es_rescan_chg_scratch.push(scratch);
    r
}

pub(crate) fn rescan_chg_forced_walk<'mcx>(
    node: &mut PlanStateNode<'mcx>,
    plan: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    chg: &types_nodes::bitmapset::Bitmapset<'mcx>,
) -> PgResult<()> {
    let base = plan.as_plan().expect("plan-tree node");
    if !estate.es_subplan_expr_states.is_empty() {
        crate::nodesubplan::mark_hashed_subplans_stale(estate, chg)?;
    }

    if let Some(id) = node.ps_expr_context() {
        estate.ecxt_mut(id).rescan();
    }
    match node {
        PlanStateNode::Instrumented(w) => {
            ::instrument::instr_end_loop(&mut estate.es_instrumentation[w.instr_idx as usize]);
            return exec_re_scan_with_chg(&mut w.inner, plan, estate, chg);
        }
        // ExecReScanResult: the outer rescan waits while its chgParam is
        // pending, so a false one-time filter never runs the child.
        PlanStateNode::Result(rs) => {
            rs.rs_done = false;
            rs.rs_checkqual = rs.resconstantqual.is_some();
            if let Some(outer) = rs.outer.as_deref_mut() {
                let outer_plan = base.lefttree.expect("Result outer plan");
                accumulate_outer_chg(&mut rs.outer_chg, outer_plan, estate, chg, -1)?;
                if rs.outer_chg.is_empty() {
                    exec_re_scan(outer, estate)?;
                }
            }
        }
        PlanStateNode::ProjectSet(ps) => {
            crate::nodeprojectset::exec_re_scan_project_set_local(ps)?;
            exec_re_scan_with_chg(
                &mut ps.outer,
                base.lefttree.expect("ProjectSet outer plan"),
                estate,
                chg,
            )?;
        }
        PlanStateNode::SeqScan(ss) => ::nodeseqscan::exec_rescan_seq_scan(ss, estate)?,
        PlanStateNode::SampleScan(ss) => ::nodesamplescan::exec_rescan_sample_scan(ss, estate)?,
        PlanStateNode::FunctionScan(fs) => {
            ::nodefunctionscan::exec_rescan_function_scan_chg(fs, estate, chg)?
        }
        PlanStateNode::ValuesScan(vs) => ::nodevaluesscan::exec_rescan_values_scan(vs, estate)?,
        PlanStateNode::ForeignScan(fs) => {
            let fs = &mut **fs;
            let mut outer = fs
                .outer
                .as_deref_mut()
                .map(|o| crate::procnode::ForeignOuterChg {
                    node: o,
                    plan: base.lefttree.expect("ForeignScan outer plan"),
                    chg,
                });
            ::nodeforeignscan::exec_rescan_foreign_scan(
                &mut fs.state,
                outer.as_mut(),
                estate,
                true,
            )?
        }
        // C drops the tuplestore whenever chgParam is non-NULL.
        PlanStateNode::TableFuncScan(ts) => {
            ::nodetablefuncscan::exec_rescan_table_func_scan_chg(ts, estate)?
        }
        PlanStateNode::CteScan(cs) => ::nodectescan::exec_rescan_cte_scan_chg(cs, estate, chg)?,
        PlanStateNode::WorkTableScan(wts) => {
            ::nodeworktablescan::exec_rescan_work_table_scan(wts, estate)?
        }
        PlanStateNode::NamedTuplestoreScan(nts) => {
            ::nodenamedtuplestorescan::exec_rescan_named_tuplestore_scan(nts, estate)?;
        }
        // Inner gets chg + wtParam (C: bms_add_member onto the deferred set).
        PlanStateNode::RecursiveUnion(ru) => {
            let ru = &mut **ru;
            ::noderecursiveunion::exec_rescan_recursive_union(&mut ru.state, estate);
            exec_re_scan_with_chg(
                &mut ru.outer,
                base.lefttree.expect("RecursiveUnion outer plan"),
                estate,
                chg,
            )?;
            let mcx = estate.es_query_cxt;
            let mut inner_chg = chg.clone_in(mcx)?;
            inner_chg.add_member(mcx, ru.state.plan.wtParam)?;
            exec_re_scan_with_chg(&mut ru.inner, ru.state.inner_plan, estate, &inner_chg)?;
        }
        PlanStateNode::IndexScan(is) => ::nodeindexscan::exec_rescan_index_scan(is, estate)?,
        PlanStateNode::TidScan(ts) => ::nodetidscan::exec_rescan_tid_scan(ts, estate)?,
        PlanStateNode::TidRangeScan(ts) => {
            ::nodetidrangescan::exec_rescan_tid_range_scan(ts, estate)?
        }
        PlanStateNode::IndexOnlyScan(ios) => {
            ::nodeindexonlyscan::exec_rescan_index_only_scan(ios, estate)?
        }
        PlanStateNode::Agg(aps) => {
            // ExecReScanAgg (nodeAgg.c:4478-4500): a filled, never-spilled AGG_HASHED table is kept
            // when the outer subtree sees none of the changed params (its chgParam stays NULL) and
            // none of them feeds an aggregate argument (Agg.aggParams, subselect.c:2848).
            let agg_plan = aps.agg.plan; // `sorted_groups`' plan where it stands in for `base`
            let outer_plan = agg_plan.plan.lefttree.expect("Agg outer plan");
            let outer_sees_chg =
                chg.overlap(&outer_plan.as_plan().expect("plan-tree node").allParam);
            // nodes.h AggStrategy: AGG_HASHED (types_pathnodes is not a
            // dependency of this crate).
            const AGG_HASHED: u32 = 2;
            if agg_plan.aggstrategy == AGG_HASHED
                && !outer_sees_chg
                && !chg.overlap(&agg_plan.aggParams)
            {
                if ::nodeagg::exec_rescan_agg(&mut aps.agg, estate) {
                    exec_re_scan(&mut aps.outer, estate)?;
                }
            } else {
                ::nodeagg::exec_rescan_agg_chg(&mut aps.agg, estate);
                exec_re_scan_with_chg(&mut aps.outer, outer_plan, estate, chg)?;
            }
        }
        PlanStateNode::WindowAgg(w) => {
            ::nodewindowagg::exec_rescan_window_agg(&mut w.state, estate);
            exec_re_scan_with_chg(
                &mut w.outer,
                base.lefttree.expect("WindowAgg outer plan"),
                estate,
                chg,
            )?;
        }
        PlanStateNode::Material(m) => {
            let m = &mut **m;
            ::nodematerial::exec_rescan_material_chg(&mut m.state, estate);
            exec_re_scan_with_chg(
                &mut m.outer,
                base.lefttree.expect("Material outer plan"),
                estate,
                chg,
            )?;
        }
        PlanStateNode::Memoize(m) => {
            let m = &mut **m;
            ::nodememoize::exec_rescan_memoize(&mut m.state);
            let outer_plan = base.lefttree.expect("Memoize outer plan");
            // UpdateChangedParamSet: chg ∩ outer allParam accumulates into outer_chg (C
            // outerPlan->chgParam).
            let outer_allparam = &outer_plan.as_plan().expect("plan node").allParam;
            let mcx = estate.es_query_cxt;
            let mut x = chg.next_member(-1);
            while x >= 0 {
                if outer_allparam.is_member(x) {
                    m.outer_chg.add_member(mcx, x)?;
                }
                x = chg.next_member(x);
            }
            if m.outer_chg.is_empty() {
                exec_re_scan(&mut m.outer, estate)?;
            } else if m
                .outer_chg
                .nonempty_difference(::nodememoize::keyparamids(&m.state))
            {
                ::nodememoize::exec_rescan_memoize_purge(&mut m.state);
            }
        }
        PlanStateNode::Sort(s) => {
            ::nodesort::exec_rescan_sort_chg(&mut s.state, estate);
            exec_re_scan_with_chg(
                &mut s.outer,
                base.lefttree.expect("Sort outer plan"),
                estate,
                chg,
            )?;
        }
        PlanStateNode::IncrementalSort(s) => {
            let s = &mut **s;
            ::nodeincrementalsort::exec_rescan_incremental_sort(&mut s.state, estate)?;
            exec_re_scan_with_chg(
                &mut s.outer,
                base.lefttree.expect("IncrementalSort outer plan"),
                estate,
                chg,
            )?;
        }
        PlanStateNode::Unique(u) => {
            ::nodeunique::exec_rescan_unique(&mut u.state, estate);
            exec_re_scan_with_chg(
                &mut u.outer,
                base.lefttree.expect("Unique outer plan"),
                estate,
                chg,
            )?;
        }
        PlanStateNode::Group(g) => {
            ::nodegroup::exec_rescan_group(&mut g.state, estate);
            exec_re_scan_with_chg(
                &mut g.outer,
                base.lefttree.expect("Group outer plan"),
                estate,
                chg,
            )?;
        }
        PlanStateNode::Limit(l) => {
            let crate::procnode::LimitNode { state, outer } = l;
            ::nodelimit::exec_rescan_limit(state, &mut **outer, estate)?;
            exec_re_scan_with_chg(outer, base.lefttree.expect("Limit outer plan"), estate, chg)?;
        }
        // ExecReScanLockRows: child rescanned when its chgParam is NULL.
        PlanStateNode::LockRows(l) => {
            let l = &mut **l;
            exec_re_scan_with_chg(
                &mut l.outer,
                base.lefttree.expect("LockRows outer plan"),
                estate,
                chg,
            )?;
        }
        PlanStateNode::ModifyTable(_) => return Err(super::modify_table_rescan_error()),
        PlanStateNode::BitmapHeapScan(b) => {
            let b = &mut **b;
            ::nodebitmapheapscan::exec_rescan_bitmap_heap_scan(&mut b.scan, estate)?;
            exec_re_scan_with_chg(
                &mut b.bitmapqual,
                base.lefttree.expect("BitmapHeapScan bitmapqual plan"),
                estate,
                chg,
            )?;
        }
        PlanStateNode::BitmapIndexScan(biss) => {
            ::nodebitmapindexscan::exec_rescan_bitmap_index_scan(biss, estate)?
        }
        PlanStateNode::BitmapAnd(bc) => {
            let subplans = &plan.as_bitmap_and().expect("BitmapAnd plan").bitmapplans;
            for (sub, sub_plan) in bc.substates.iter_mut().zip(subplans.iter()) {
                exec_re_scan_with_chg(sub, sub_plan, estate, chg)?;
            }
        }
        PlanStateNode::BitmapOr(bc) => {
            let subplans = &plan.as_bitmap_or().expect("BitmapOr plan").bitmapplans;
            for (sub, sub_plan) in bc.substates.iter_mut().zip(subplans.iter()) {
                exec_re_scan_with_chg(sub, sub_plan, estate, chg)?;
            }
        }
        // ExecReScanNestLoop: the inner is rescanned per outer tuple by
        // ExecNestLoop, never here (nodeNestloop.c:389); its chgParam waits.
        PlanStateNode::NestLoop(nl) => {
            exec_re_scan_with_chg(
                &mut nl.outer,
                base.lefttree.expect("NestLoop outer plan"),
                estate,
                chg,
            )?;
            nl.state.defer_inner_chg(estate.es_query_cxt, chg)?;
            ::nodenestloop::exec_rescan_nest_loop(&mut nl.state);
        }
        PlanStateNode::HashJoin(hj) => {
            let hj = &mut **hj;
            let inner_plan = base.righttree.expect("HashJoin Hash plan");
            let inner_chg = chg.overlap(&inner_plan.as_plan().expect("plan node").allParam);
            exec_re_scan_with_chg(
                &mut hj.outer,
                base.lefttree.expect("HashJoin outer plan"),
                estate,
                chg,
            )?;
            if inner_chg {
                ::nodehashjoin::exec_rescan_hash_join_chg(
                    &mut hj.state,
                    &mut hj.hash.state,
                    estate,
                )?;
                let hash_child_plan = inner_plan
                    .as_plan()
                    .unwrap()
                    .lefttree
                    .expect("Hash child plan");
                exec_re_scan_with_chg(&mut hj.hash.child, hash_child_plan, estate, chg)?;
            } else {
                let inner = ::nodehashjoin::exec_rescan_hash_join(
                    &mut hj.state,
                    &mut hj.hash.state,
                    estate,
                )?;
                if inner == ::nodehashjoin::RescanInner::Rescan {
                    exec_re_scan(&mut hj.hash.child, estate)?;
                }
            }
        }
        PlanStateNode::MergeJoin(mj) => {
            let mj = &mut **mj;
            exec_re_scan_with_chg(
                &mut mj.outer,
                base.lefttree.expect("MergeJoin outer plan"),
                estate,
                chg,
            )?;
            exec_re_scan_with_chg(
                &mut mj.inner,
                base.righttree.expect("MergeJoin inner plan"),
                estate,
                chg,
            )?;
            ::nodemergejoin::exec_rescan_merge_join(&mut mj.state, estate);
        }
        PlanStateNode::Append(a) => {
            let a = &mut **a;
            // Async requests are reset (drained) before the subplans rescan.
            let append_plan: &'mcx types_nodes::plannodes::Append<'mcx> = a.state.plan;
            ::nodeappend::exec_rescan_append_chg(
                &mut a.state,
                estate,
                &mut crate::procnode::AppendChildrenDriver {
                    substates: &mut a.substates,
                    pending_chg: &mut a.pending_chg,
                    subplan_origin: &a.subplan_origin,
                    subplans: &append_plan.appendplans,
                },
                chg,
            )?;
            // A child with pending chgParam is rescanned by its first
            // ExecProcNode/ExecAsyncRequest, so a pruned child never
            // evaluates its runtime keys.
            let subplans = &plan.as_append().expect("Append plan").appendplans;
            for ((sub, &origin), pending) in a
                .substates
                .iter_mut()
                .zip(a.subplan_origin.iter())
                .zip(a.pending_chg.iter_mut())
            {
                let sub_plan = subplans.nth(origin as usize);
                accumulate_outer_chg(pending, sub_plan, estate, chg, -1)?;
                if pending.is_empty() {
                    exec_re_scan(sub, estate)?;
                }
            }
        }
        PlanStateNode::MergeAppend(m) => {
            let m = &mut **m;
            let subplans = &plan.as_merge_append().expect("MergeAppend plan").mergeplans;
            for (sub, &origin) in m.substates.iter_mut().zip(m.subplan_origin.iter()) {
                exec_re_scan_with_chg(sub, subplans.nth(origin as usize), estate, chg)?;
            }
            ::nodemergeappend::exec_rescan_merge_append_chg(&mut m.state, chg);
        }
        PlanStateNode::SubqueryScan(s) => {
            let s = &mut **s;
            ::execscan::exec_scan_rescan(&mut s.ss, estate);
            let sub_plan = plan
                .as_subquery_scan()
                .expect("SubqueryScan plan")
                .subplan
                .expect("SubqueryScan subplan");
            exec_re_scan_with_chg(&mut s.subplan, sub_plan, estate, chg)?;
        }
        // Changed params force the full SetOp rebuild (C's chgParam-nonnull arm);
        // a child with changed params is left for its next pull (nodeSetOp.c:742).
        PlanStateNode::SetOp(s) => {
            let s = &mut **s;
            ::nodesetop::exec_rescan_set_op_chg(&mut s.state, estate);
            let outer_plan = base.lefttree.expect("SetOp outer plan");
            accumulate_outer_chg(&mut s.outer_chg, outer_plan, estate, chg, -1)?;
            if s.outer_chg.is_empty() {
                exec_re_scan(&mut s.outer, estate)?;
            }
            let inner_plan = base.righttree.expect("SetOp inner plan");
            accumulate_outer_chg(&mut s.inner_chg, inner_plan, estate, chg, -1)?;
            if s.inner_chg.is_empty() {
                exec_re_scan(&mut s.inner, estate)?;
            }
        }
        // The outer child waits for its next pull, as under C's chgParam; rescan_param reaches it unintersected.
        PlanStateNode::Gather(g) => {
            let outer_plan = base.lefttree.expect("Gather outer plan");
            let g = &mut **g;
            accumulate_outer_chg(
                &mut g.state.outer_chg,
                outer_plan,
                estate,
                chg,
                g.state.rescan_param,
            )?;
            if g.state.outer_chg.is_empty() {
                exec_re_scan(&mut g.outer, estate)?;
            }
        } // nodeModifyTable.c:5322: elog(ERROR), never a panic.
    }
    Ok(())
}

// The Gather/GatherMerge rescan chgParam build: chg ∩ child allParam
// (UpdateChangedParamSet) plus rescan_param when assigned (direct
// bms_add_member in ExecReScanGather/ExecReScanGatherMerge).
pub(crate) fn accumulate_outer_chg<'mcx>(
    outer_chg: &mut types_nodes::bitmapset::Bitmapset<'mcx>,
    outer_plan: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    chg: &types_nodes::bitmapset::Bitmapset<'mcx>,
    rescan_param: i32,
) -> PgResult<()> {
    let mcx = estate.es_query_cxt;
    let outer_allparam = &outer_plan.as_plan().expect("plan node").allParam;
    let mut x = chg.next_member(-1);
    while x >= 0 {
        if outer_allparam.is_member(x) {
            outer_chg.add_member(mcx, x)?;
        }
        x = chg.next_member(x);
    }
    if rescan_param >= 0 {
        outer_chg.add_member(mcx, rescan_param)?;
    }
    Ok(())
}
