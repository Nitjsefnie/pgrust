//! ExecInitHashJoin (nodeHashjoin.c).

use super::*;

/// `ExecInitHashJoin` minus child linkage.
#[allow(clippy::too_many_arguments)]
pub fn exec_init_hash_join<'mcx>(
    node: &'mcx HashJoin<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
    result_desc: Rc<TupleDescData<'static>>,
    outer_desc: &Rc<TupleDescData<'static>>,
    inner_desc: Rc<TupleDescData<'static>>,
    init_hash: impl FnOnce(
        &mut EStateData<'mcx>,
        Rc<TupleDescData<'static>>,
        &[::types_core::Oid],
        &[::types_core::Oid],
        &[::types_core::Oid],
        &[bool],
        bool,
    ) -> PgResult<HashState<'mcx>>,
) -> PgResult<(HashJoinState<'mcx>, HashState<'mcx>)> {
    debug_assert!(eflags & (EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK) == 0);
    assert!(
        matches!(
            node.join.jointype,
            JoinType::JOIN_INNER
                | JoinType::JOIN_LEFT
                | JoinType::JOIN_RIGHT
                | JoinType::JOIN_FULL
                | JoinType::JOIN_SEMI
                | JoinType::JOIN_ANTI
                | JoinType::JOIN_RIGHT_SEMI
                | JoinType::JOIN_RIGHT_ANTI
        ),
        "ExecInitHashJoin (nodeHashjoin.c): unrecognized join type {:?}",
        node.join.jointype
    );
    let mcx = estate.es_query_cxt;
    let hj_fill_outer = matches!(
        node.join.jointype,
        JoinType::JOIN_LEFT | JoinType::JOIN_ANTI | JoinType::JOIN_FULL
    );
    let hj_fill_inner = matches!(
        node.join.jointype,
        JoinType::JOIN_RIGHT | JoinType::JOIN_RIGHT_ANTI | JoinType::JOIN_FULL
    );
    let hj_NullInnerTupleSlot = if hj_fill_outer {
        Some(exec_init_null_tuple_slot(estate, inner_desc.clone()))
    } else {
        None
    };
    let hj_NullOuterTupleSlot = if hj_fill_inner {
        Some(exec_init_null_tuple_slot(estate, outer_desc.clone()))
    } else {
        None
    };
    let hj_OuterTupleSlot =
        estate.exec_init_extra_tuple_slot(Some(outer_desc.clone()), TupleSlotKind::MinimalTuple);

    // get_op_hash_functions -> (outer_hashfn, inner_hashfn); outer is left.
    // hash_strict[i] = op_strict(hashop), C ExecInitHashJoin.
    let n = node.hashoperators.len();
    let mut outer_hashfns: ::mcx::PgVec<'mcx, ::types_core::Oid> = ::mcx::PgVec::new_in(mcx);
    let mut inner_hashfns: ::mcx::PgVec<'mcx, ::types_core::Oid> = ::mcx::PgVec::new_in(mcx);
    let mut collations: ::mcx::PgVec<'mcx, ::types_core::Oid> = ::mcx::PgVec::new_in(mcx);
    let mut hash_strict: ::mcx::PgVec<'mcx, bool> = ::mcx::PgVec::new_in(mcx);
    for i in 0..n {
        let hashop = node.hashoperators.nth(i);
        // C nodeHashjoin.c:855-861: a hash operator without hash support
        // functions is a catchable elog(ERROR) (XX000), not a crash.
        let (left, right) = lsyscache::get_op_hash_functions(hashop)?.ok_or_else(|| {
            Box::new(PgError::error(format!(
                "could not find hash function for hash operator {hashop}"
            )))
        })?;
        outer_hashfns.push(left);
        inner_hashfns.push(right);
        collations.push(node.hashcollations.nth(i));
        hash_strict.push(lsyscache::op_strict(hashop)?);
    }

    let params = estate.param_bind();
    // C ExecInitHashJoin compiles the outer hash keys with the HashJoinState
    // parent, so SubPlans are legal in them.
    //
    // keep_nulls: C passes HJ_FILL_OUTER, so a strict NULL key ends the probe
    // hash before any later key is evaluated.
    let outer_hash_expr = ::executils::with_subplan_compile_env(estate, |env| {
        exec_build_hash32_from_exprs(
            mcx,
            outer_desc,
            &node.hashkeys,
            &outer_hashfns,
            &collations,
            &hash_strict,
            hj_fill_outer,
            0,
            params,
            env,
        )
    })?;

    let ps_ExprContext = estate.exec_assign_expr_context();
    let ps_ResultTupleSlot =
        estate.exec_init_extra_tuple_slot(Some(result_desc.clone()), TupleSlotKind::Virtual);
    let (proj, hashclauses, joinqual, otherqual) =
        ::executils::with_subplan_compile_env(estate, |env| -> PgResult<_> {
            let proj = exec_build_projection_info_subplans(
                mcx,
                &node.join.plan.targetlist,
                None,
                params,
                env,
            )?;
            let hashclauses = exec_init_qual_subplans(mcx, &node.hashclauses, params, env)?;
            let joinqual = exec_init_qual_subplans(mcx, &node.join.joinqual, params, env)?;
            let otherqual = exec_init_qual_subplans(mcx, &node.join.plan.qual, params, env)?;
            Ok((proj, hashclauses, joinqual, otherqual))
        })?;

    // C: the inner hash_expr gets keep_nulls = HJ_FILL_INNER.
    let hash_state = init_hash(
        estate,
        inner_desc,
        &inner_hashfns,
        &outer_hashfns,
        &collations,
        &hash_strict,
        hj_fill_inner,
    )?;
    let hash_node = node
        .join
        .plan
        .righttree
        .expect("HashJoin without a Hash inner plan")
        .as_hash()
        .expect("HashJoin inner is a Hash node");

    // The Hash sub-node has no Instrumented wrapper; MultiExecHash provides
    // its own instrumentation over this slot.
    let hash_instr = if estate.es_instrument != 0 {
        let idx =
            usize::try_from(hash_node.plan.plan_node_id).expect("plan_node_id is non-negative");
        if estate.es_instrumentation.len() <= idx {
            let grow = idx + 1 - estate.es_instrumentation.len();
            estate
                .es_instrumentation
                .try_reserve(grow)
                .map_err(|_| estate.es_query_cxt.oom(grow))?;
            ::mcx::pgvec_resize(
                &mut estate.es_instrumentation,
                idx + 1,
                ::types_core::instrument::Instrumentation::default(),
            )?;
        }
        ::instrument::instr_init(&mut estate.es_instrumentation[idx], estate.es_instrument);
        Some(idx as u32)
    } else {
        None
    };
    // This node's own slot is init'ed by the Instrumented wrapper.
    let js_instr = if estate.es_instrument != 0 {
        Some(u32::try_from(node.join.plan.plan_node_id).expect("plan_node_id is non-negative"))
    } else {
        None
    };

    let hjstate = HashJoinState {
        plan: node,
        ps_ExprContext,
        ps_ResultTupleDesc: Some(result_desc),
        ps_ResultTupleSlot,
        proj,
        hashclauses,
        joinqual,
        otherqual,
        outer_hash_expr,
        js_single_match: node.join.inner_unique || node.join.jointype == JoinType::JOIN_SEMI,
        hj_fill_outer,
        hj_fill_inner,
        hj_NullInnerTupleSlot,
        hj_NullOuterTupleSlot,
        hj_OuterTupleSlot,
        hj_FirstOuterTupleSlot: None,
        hj_JoinState: HJ_BUILD_HASHTABLE,
        hj_CurHashValue: 0,
        hj_CurBucketNo: 0,
        hj_CurSkewBucketNo: INVALID_SKEW_BUCKET_NO,
        hj_CurTuple: core::ptr::null_mut(),
        hj_MatchedOuter: false,
        hj_OuterNotEmpty: false,
        outer_saved_scratch: PgVec::new_in(mcx),
        inner_saved_scratch: PgVec::new_in(mcx),
        hash_instr,
        js_instr,
    };
    Ok((hjstate, hash_state))
}

pub(super) fn exec_init_null_tuple_slot<'mcx>(
    estate: &mut EStateData<'mcx>,
    desc: Rc<TupleDescData<'static>>,
) -> ExecSlotId {
    let mcx = estate.es_query_cxt;
    let slot_id = estate.exec_init_extra_tuple_slot(Some(desc), TupleSlotKind::Virtual);
    exectuples::exec_store_all_null_tuple(&mut estate.es_tupleTable[slot_id.0 as usize], mcx);
    slot_id
}
