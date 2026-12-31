//! ExecInitAgg (nodeAgg.c).

mod aggregate;
use aggregate::*;

use super::*;
use ::mcx::Mcx;

/// `ExecInitAgg` (nodeAgg.c).
pub fn exec_init_agg<'mcx>(
    node: &'mcx Agg<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
    result_desc: Rc<TupleDescData<'static>>,
    outer_desc: Option<Rc<TupleDescData<'static>>>,
) -> PgResult<AggStateData<'mcx>> {
    let mcx = estate.es_query_cxt;
    let has_grouping_sets = !node.groupingSets.is_nil() || !node.chain.is_nil();
    check_plan(node, has_grouping_sets);
    let agg_ctx_name = if node.aggstrategy == AGG_HASHED {
        "HashAgg hash table"
    } else {
        "AggContext"
    };
    let aggcontext = mcx.context().new_child_wholesale(agg_ctx_name);
    let mut agg_node = make_agg_state_node(mcx, aggcontext)?;
    if has_grouping_sets {
        // SAFETY: just made; no other pointer to it is in use before the programs are compiled.
        unsafe { agg_node.as_mut() }.add_set_contexts(gsets::max_sorted_sets(node), || {
            mcx.context().new_child_wholesale("AggContext")
        });
    }
    let fm_agg_node: FmNodePtr = Some(agg_node.cast());
    let tmpcontext = estate.create_expr_context();
    let ps_ExprContext = estate.exec_assign_expr_context();
    let ps_ResultTupleSlot =
        estate.exec_init_extra_tuple_slot(Some(result_desc.clone()), TupleSlotKind::Virtual);

    let (by_aggno, numtrans) = aggrefs_by_number(node, mcx)?;
    let numaggs = by_aggno.len();
    let userid = miscinit_seams::get_user_id::call();
    let mut peragg: PgVec<'mcx, PerAggData<'mcx>> = PgVec::new_in(mcx);
    peragg
        .try_reserve(numaggs)
        .map_err(|_| mcx.oom(numaggs * core::mem::size_of::<PerAggData<'_>>()))?;
    let mut tr = Transitions::new(mcx, numtrans)?;
    let params = estate.param_bind();
    for agg in by_aggno.iter() {
        let agg = agg.expect("planner aggno numbering has gaps");
        peragg.push(init_aggregate(
            node,
            estate,
            (tmpcontext, ps_ExprContext),
            userid,
            agg,
            &mut tr,
        )?);
    }

    for pa in peragg.iter_mut() {
        pa.trans_shared = tr.shared[pa.transno as usize];
    }

    let mut pergroup: PgVec<'mcx, AggPerGroup> = vec_with_capacity_in(mcx, numtrans)?;
    ::mcx::pgvec_resize(
        &mut pergroup,
        numtrans,
        AggPerGroup {
            trans_value: Datum::null(),
            trans_value_is_null: true,
            no_trans_value: true,
        },
    )?;
    let pergroup_base = NonNull::new(pergroup.as_mut_ptr()).unwrap();

    hook_presorted(
        mcx,
        &mut tr,
        agg_node,
        pergroup_base,
        estate.ecxt(tmpcontext).per_tuple_mcx(),
    )?;
    let (agg_values_base, agg_nulls_base) = {
        let ecxt = estate.ecxt_mut(ps_ExprContext);
        ::mcx::pgvec_resize(&mut ecxt.ecxt_aggvalues, numaggs, Datum::null())?;
        ::mcx::pgvec_resize(&mut ecxt.ecxt_aggnulls, numaggs, true)?;
        (
            NonNull::new(ecxt.ecxt_aggvalues.as_mut_ptr()).unwrap(),
            NonNull::new(ecxt.ecxt_aggnulls.as_mut_ptr()).unwrap(),
        )
    };

    let specs = transition_specs(
        mcx,
        &tr,
        pergroup_base,
        node.aggsplit & AGGSPLITOP_COMBINE != 0,
    )?;
    let explain_only = eflags & EXEC_FLAG_EXPLAIN_ONLY != 0;
    let mut evaltrans_spill = None;
    let (mut evaltrans, perhash, persort, gs) = if has_grouping_sets {
        let gs = gsets::init_grouping_sets(
            node,
            estate,
            outer_desc,
            &specs,
            numtrans,
            fm_agg_node,
            params,
            tmpcontext,
            explain_only,
        )?;
        (None, None, None, Some(gs))
    } else if node.aggstrategy == AGG_HASHED {
        let mut ph = init_perhash(node, estate, numtrans, explain_only)?;
        // Hash/match evaluation allocates in tmpcontext per-tuple memory,
        // reset per input row by every drive loop — C BuildTupleHashTable's
        // tempcxt (nodeAgg.c init_hash_table). Above all: probing a
        // compressed/external by-ref grouping key detoasts per PROBE; a
        // query-lifetime context there is memory ∝ input rows, invisible to
        // hash_agg_check_limits — high-NDV text-key hash aggregation must
        // stay bounded by entering spill mode, not grow with the scan.
        // SAFETY: the tmpcontext ExprContext outlives the table (same
        // estate, arena-boxed).
        unsafe {
            ph.hashtable
                .set_temp_ctx_raw(estate.ecxt(tmpcontext).per_tuple_mcx())
        };
        let evaltrans = ::executils::with_subplan_compile_env(estate, |env| {
            ::execexpr::exec_build_agg_trans_hashed_subplans(
                mcx,
                &specs,
                ph.pergroup_cell,
                fm_agg_node,
                params,
                env,
            )
        })?;
        evaltrans_spill = Some(::executils::with_subplan_compile_env(estate, |env| {
            ::execexpr::exec_build_agg_trans_hashed_nullcheck_subplans(
                mcx,
                &specs,
                ph.pergroup_cell,
                fm_agg_node,
                params,
                env,
            )
        })?);
        (Some(evaltrans), Some(ph), None, None)
    } else {
        let mut persort = if node.aggstrategy == AGG_SORTED {
            Some(init_persort(node, estate)?)
        } else {
            None
        };
        if let Some(ps) = persort.as_mut() {
            // The boundary eq detoasts compressed by-ref keys through the
            // frame's result mcx; C runs it in tmpcontext per-tuple memory
            // (ExecQualAndReset), which agg_retrieve_sorted resets per row.
            // SAFETY: the tmpcontext ExprContext outlives the program (same
            // estate).
            if let Some(eq) = ps.eq.as_mut() {
                unsafe { eq.arm_result_mcx_raw(estate.ecxt(tmpcontext).per_tuple_mcx()) };
            }
        }
        let evaltrans = ::executils::with_subplan_compile_env(estate, |env| {
            ::execexpr::exec_build_agg_trans_subplans(mcx, &specs, fm_agg_node, params, env)
        })?;
        (Some(evaltrans), None, persort, None)
    };
    for et in evaltrans.iter_mut().chain(evaltrans_spill.iter_mut()) {
        // SAFETY: the tmpcontext ExprContext outlives the program (same estate).
        unsafe { et.arm_result_mcx_raw(estate.ecxt(tmpcontext).per_tuple_mcx()) };
    }
    let bind = AggBind {
        values: agg_values_base,
        nulls: agg_nulls_base,
        naggs: numaggs as u32,
        win: None,
        grouping: gs.as_ref().map(|g| g.grouping_cell()),
    };
    let (proj, qual) = ::executils::with_subplan_compile_env(estate, |env| -> PgResult<_> {
        let env = env.map(|mut e| {
            e.agg = Some(bind);
            e
        });
        let proj = exec_build_agg_projection_info_subplans(
            mcx,
            &node.plan.targetlist,
            None,
            bind,
            params,
            env,
        )?;
        let qual = exec_build_agg_qual_subplans(mcx, &node.plan.qual, bind, params, env)?;
        Ok((proj, qual))
    })?;
    let mut qual = qual;
    if let Some(q) = qual.as_mut() {
        // HAVING callees allocate by-ref results through the frame's result
        // mcx; C evaluates the qual in the output ExprContext's per-tuple
        // memory, reset per group.
        // SAFETY: the ps_ExprContext outlives the program (same estate).
        unsafe { q.arm_result_mcx_raw(estate.ecxt(ps_ExprContext).per_tuple_mcx()) };
    }

    Ok(AggStateData {
        plan: node,
        ps_ExprContext,
        tmpcontext,
        agg_node,
        ps_ResultTupleDesc: Some(result_desc),
        ps_ResultTupleSlot,
        proj,
        evaltrans,
        evaltrans_spill,
        peragg,
        trans_init: tr.init,
        trans_typ: tr.typ,
        _pergroup: pergroup,
        pergroup_base,
        agg_values_base,
        agg_nulls_base,
        agg_done: false,
        skip_final: node.aggsplit & AGGSPLITOP_SKIPFINAL != 0,
        numtrans,
        perhash,
        persort,
        gsets: gs,
        pertrans_sort: tr.sorts,
        qual,
        instr_idx: None,
    })
}

pub(super) fn init_persort<'mcx>(
    node: &'mcx Agg<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<PerSortData<'mcx>> {
    let mcx = estate.es_query_cxt;
    let outer_plan = node
        .plan
        .lefttree
        .and_then(Node::as_plan)
        .unwrap_or_else(|| panic!("ExecInitAgg (nodeAgg.c): Agg without an outer plan"));
    let outer_desc = execscan::exec_type_from_tl(mcx, &outer_plan.targetlist)?;

    let num_cols = node.numCols as usize;
    debug_assert!(node.grpColIdx.len() == num_cols && node.grpOperators.len() == num_cols);
    let eq = if num_cols > 0 {
        let mut eqfuncoids: PgVec<'mcx, Oid> = vec_with_capacity_in(mcx, num_cols)?;
        for &op in node.grpOperators {
            eqfuncoids.push(lsyscache::get_opcode(op)?);
        }
        Some(::execexpr::exec_build_grouping_equal(
            mcx,
            &outer_desc,
            &outer_desc,
            node.grpColIdx,
            &eqfuncoids,
            node.grpCollations,
        )?)
    } else {
        None
    };
    let first_slot = exectuples::make_tuple_table_slot(
        mcx,
        TupleSlotKind::MinimalTuple,
        Some(outer_desc.clone()),
    );
    let pending_slot =
        exectuples::make_tuple_table_slot(mcx, TupleSlotKind::MinimalTuple, Some(outer_desc));
    let slot_mcx = make_owned_context(mcx, mcx.context().new_child("Agg Sorted Group Slots"))?;
    Ok(PerSortData {
        first_slot,
        pending_slot,
        slot_mcx,
        eq,
        have_pending: false,
    })
}

/// What the planner guarantees of an Agg's strategy, split and columns.
fn check_plan(node: &Agg<'_>, has_grouping_sets: bool) {
    if node.aggstrategy != AGG_PLAIN
        && node.aggstrategy != AGG_HASHED
        && node.aggstrategy != AGG_SORTED
        && node.aggstrategy != AGG_MIXED
    {
        types_error::elog_error!(
            "ExecInitAgg (nodeAgg.c): aggstrategy {} cannot happen",
            node.aggstrategy
        );
    }
    types_error::elog_assert!(
        node.aggstrategy != AGG_MIXED || has_grouping_sets,
        "ExecInitAgg (nodeAgg.c): AGG_MIXED outside grouping sets cannot happen"
    );
    assert!(
        node.aggsplit == AGGSPLIT_SIMPLE
            || node.aggsplit == AGGSPLIT_INITIAL_SERIAL
            || node.aggsplit == AGGSPLIT_FINAL_DESERIAL,
        "ExecInitAgg (nodeAgg.c): aggsplit {} cannot happen",
        node.aggsplit
    );
    assert!(
        node.aggsplit == AGGSPLIT_SIMPLE || !has_grouping_sets,
        "ExecInitAgg (nodeAgg.c): partial aggregation under grouping sets cannot happen"
    );
    if node.aggstrategy == AGG_PLAIN && node.numCols != 0 {
        types_error::elog_error!(
            "ExecInitAgg (nodeAgg.c): AGG_PLAIN with grouping columns cannot happen"
        );
    }
}

type AggrefNode<'mcx> = (Node<'mcx>, &'mcx Aggref<'mcx>);

/// The Aggrefs of the target list and the qual by aggno, and the number of transition states.
fn aggrefs_by_number<'mcx>(
    node: &'mcx Agg<'mcx>,
    mcx: Mcx<'mcx>,
) -> PgResult<(PgVec<'mcx, Option<AggrefNode<'mcx>>>, usize)> {
    let mut aggrefs: PgVec<'mcx, (Node<'mcx>, &'mcx Aggref<'mcx>)> = PgVec::new_in(mcx);
    for tle in node.plan.targetlist.iter() {
        collect_aggrefs(tle, &mut aggrefs)?;
    }
    for q in node.plan.qual.iter() {
        collect_aggrefs(q, &mut aggrefs)?;
    }
    let numaggs = aggrefs.iter().map(|(_, a)| a.aggno + 1).max().unwrap_or(0) as usize;

    let mut by_aggno: PgVec<'mcx, Option<(Node<'mcx>, &'mcx Aggref<'mcx>)>> =
        vec_with_capacity_in(mcx, numaggs)?;
    by_aggno.resize(numaggs, None);
    let mut numtrans = 0usize;
    for &(anode, aggref) in aggrefs.iter() {
        let (aggno, transno) = (aggref.aggno, aggref.aggtransno);
        assert!(
            aggno >= 0 && transno >= 0,
            "Aggref without planner aggno/aggtransno"
        );
        assert!((aggno as usize) < numaggs, "Aggref.aggno out of range");
        if let Some((_, prev)) = by_aggno[aggno as usize] {
            assert!(
                prev.aggfnoid == aggref.aggfnoid && prev.aggtransno == transno,
                "shared aggno with diverging Aggrefs"
            );
        }
        by_aggno[aggno as usize] = Some((anode, aggref));
        numtrans = numtrans.max(transno as usize + 1);
    }
    Ok((by_aggno, numtrans))
}
