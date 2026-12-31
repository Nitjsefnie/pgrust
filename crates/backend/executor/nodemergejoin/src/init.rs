//! ExecInitMergeJoin (nodeMergejoin.c).

use super::*;

/// `ExecInitMergeJoin` minus child linkage: the caller inits the outer child
/// with `eflags`, the inner child with [`inner_child_eflags`].
pub fn exec_init_merge_join<'mcx>(
    node: &'mcx MergeJoin<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
    outer_desc: &Rc<TupleDescData<'static>>,
    inner_desc: &Rc<TupleDescData<'static>>,
    result_desc: Rc<TupleDescData<'static>>,
    inner_is_material: bool,
) -> PgResult<MergeJoinState<'mcx>> {
    debug_assert!(eflags & (EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK) == 0);
    // C has no RIGHT_SEMI merge-join arm (joinpath.c never builds one).
    types_error::elog_assert!(
        matches!(
            node.join.jointype,
            JoinType::JOIN_INNER
                | JoinType::JOIN_LEFT
                | JoinType::JOIN_RIGHT
                | JoinType::JOIN_FULL
                | JoinType::JOIN_SEMI
                | JoinType::JOIN_ANTI
                | JoinType::JOIN_RIGHT_ANTI
        ),
        "ExecInitMergeJoin (nodeMergejoin.c): unrecognized join type {:?}",
        node.join.jointype
    );
    assert!(
        !node.skip_mark_restore || node.join.joinqual.is_nil(),
        "ExecInitMergeJoin (nodeMergejoin.c): skip_mark_restore with joinqual"
    );
    let mcx = estate.es_query_cxt;
    let ps_ExprContext = estate.exec_assign_expr_context();
    let mj_OuterEContext = estate.create_expr_context();
    let mj_InnerEContext = estate.create_expr_context();

    let ps_ResultTupleSlot =
        estate.exec_init_extra_tuple_slot(Some(result_desc.clone()), TupleSlotKind::Virtual);
    let mj_MarkedTupleSlot =
        estate.exec_init_extra_tuple_slot(Some(inner_desc.clone()), TupleSlotKind::MinimalTuple);
    let mj_MarkedCtx = RetainedTupleCtx::new(mcx, "MergeJoin marked tuple")?;
    let mj_FillOuter = matches!(
        node.join.jointype,
        JoinType::JOIN_LEFT | JoinType::JOIN_ANTI | JoinType::JOIN_FULL
    );
    let mj_FillInner = matches!(
        node.join.jointype,
        JoinType::JOIN_RIGHT | JoinType::JOIN_RIGHT_ANTI | JoinType::JOIN_FULL
    );
    let mut mj_ConstFalseJoin = false;
    if matches!(
        node.join.jointype,
        JoinType::JOIN_RIGHT | JoinType::JOIN_RIGHT_ANTI | JoinType::JOIN_FULL
    ) && !check_constant_qual(&node.join.joinqual, &mut mj_ConstFalseJoin)
    {
        return Err(non_mergeable_join_cond(node.join.jointype));
    }
    let null_slot = |desc: &Rc<TupleDescData<'static>>, estate: &mut EStateData<'mcx>| {
        let slot_id = estate.exec_init_extra_tuple_slot(Some(desc.clone()), TupleSlotKind::Virtual);
        exectuples::exec_store_all_null_tuple(
            &mut estate.es_tupleTable[slot_id.0 as usize],
            estate.es_query_cxt,
        );
        slot_id
    };
    let mj_NullInnerTupleSlot = if mj_FillOuter {
        Some(null_slot(inner_desc, estate))
    } else {
        None
    };
    let mj_NullOuterTupleSlot = if mj_FillInner {
        Some(null_slot(outer_desc, estate))
    } else {
        None
    };

    let params = estate.param_bind();
    let (proj, otherqual, joinqual) =
        ::executils::with_subplan_compile_env(estate, |env| -> PgResult<_> {
            let proj = exec_build_projection_info_subplans(
                mcx,
                &node.join.plan.targetlist,
                None,
                params,
                env,
            )?;
            let otherqual = exec_init_qual_subplans(mcx, &node.join.plan.qual, params, env)?;
            let joinqual = exec_init_qual_subplans(mcx, &node.join.joinqual, params, env)?;
            Ok((proj, otherqual, joinqual))
        })?;

    let clauses = examine_quals(node, estate, mj_OuterEContext, mj_InnerEContext)?;

    // ExtraMarks only helps a Material inner without REWIND.
    let mj_ExtraMarks =
        inner_is_material && (eflags & EXEC_FLAG_REWIND) == 0 && !node.skip_mark_restore;

    Ok(MergeJoinState {
        plan: node,
        ps_ExprContext,
        mj_OuterEContext,
        mj_InnerEContext,
        ps_ResultTupleDesc: Some(result_desc),
        ps_ResultTupleSlot,
        proj,
        joinqual,
        otherqual,
        clauses,
        mj_JoinState: EXEC_MJ_INITIALIZE_OUTER,
        mj_SkipMarkRestore: node.skip_mark_restore,
        mj_ExtraMarks,
        js_single_match: node.join.inner_unique || node.join.jointype == JoinType::JOIN_SEMI,
        mj_ConstFalseJoin,
        mj_FillOuter,
        mj_FillInner,
        mj_NullInnerTupleSlot,
        mj_NullOuterTupleSlot,
        mj_MatchedOuter: false,
        mj_MatchedInner: false,
        mj_OuterTupleSlot: None,
        mj_InnerTupleSlot: None,
        mj_MarkedTupleSlot,
        mj_MarkedCtx,
        js_instr: if estate.es_instrument != 0 {
            Some(u32::try_from(node.join.plan.plan_node_id).expect("plan_node_id is non-negative"))
        } else {
            None
        },
    })
}

/// C shields the inner child with `EXEC_FLAG_MARK` unless `skip_mark_restore`.
pub fn inner_child_eflags(eflags: i32, skip_mark_restore: bool) -> i32 {
    if skip_mark_restore {
        eflags
    } else {
        eflags | EXEC_FLAG_MARK
    }
}

// check_constant_qual (nodeMergejoin.c): the planner throws away non-constant
// terms ANDed with a constant false, so a surviving non-Const term is an error.
pub(super) fn check_constant_qual(
    qual: &::types_nodes::list::NodeList<'_>,
    is_const_false: &mut bool,
) -> bool {
    for n in qual.iter() {
        let Some(con) = n.as_const() else {
            return false;
        };
        if con.constisnull || !con.constvalue.as_bool() {
            *is_const_false = true;
        }
    }
    true
}

// The two ExecMergeJoin sort-order guards (NEXTINNER compare>0, nodeMergejoin.c:902.
#[track_caller]
#[cold]
#[inline(never)]
pub(super) fn mergejoin_out_of_order() -> Box<PgError> {
    Box::new(PgError::error(
        "mergejoin input data is out of order".to_string(),
    ))
}

#[track_caller]
#[cold]
#[inline(never)]
pub(super) fn non_mergeable_join_cond(jointype: JoinType) -> Box<PgError> {
    let kind = if jointype == JoinType::JOIN_FULL {
        "FULL"
    } else {
        "RIGHT"
    };
    Box::new(
        PgError::error(format!(
            "{kind} JOIN is only supported with merge-joinable join conditions"
        ))
        .with_sqlstate(ERRCODE_FEATURE_NOT_SUPPORTED),
    )
}

pub(super) fn examine_quals<'mcx>(
    node: &'mcx MergeJoin<'mcx>,
    estate: &mut EStateData<'mcx>,
    outer_ecxt: EcxtId,
    inner_ecxt: EcxtId,
) -> PgResult<::mcx::PgVec<'mcx, MergeJoinClause<'mcx>>> {
    let mcx = estate.es_query_cxt;
    let params = estate.param_bind();
    let n = node.mergeclauses.len();
    assert_eq!(n, node.mergeFamilies.len());
    let mut out: ::mcx::PgVec<'mcx, MergeJoinClause<'mcx>> = ::mcx::PgVec::new_in(mcx);
    ::mcx::pgvec_reserve(&mut out, n)?;
    for (i, qual) in node.mergeclauses.iter().enumerate() {
        let op = qual
            .as_op_expr()
            .filter(|o| o.args.len() == 2)
            .unwrap_or_else(|| {
                panic!("MJExamineQuals (nodeMergejoin.c): mergeclause is not a binary OpExpr")
            });
        // C MJExamineQuals compiles the operands with the MergeJoinState
        // parent, so SubPlans are legal in them.
        let (mut lexpr, mut rexpr) =
            ::executils::with_subplan_compile_env(estate, |env| -> PgResult<_> {
                let l = exec_init_expr_subplans(mcx, Some(op.args.nth(0)), params, env)?
                    .expect("mergeclause left operand");
                let r = exec_init_expr_subplans(mcx, Some(op.args.nth(1)), params, env)?
                    .expect("mergeclause right operand");
                Ok((l, r))
            })?;
        // C evaluates outer key exprs in mj_OuterEContext's per-tuple memory
        // and inner key exprs in mj_InnerEContext's (MJEvalOuterValues /
        // MJEvalInnerValues); by-ref results ride the armed result mcx.
        // SAFETY: both ExprContexts outlive the programs (same estate).
        unsafe { lexpr.arm_result_mcx_raw(estate.ecxt(outer_ecxt).per_tuple_mcx()) };
        unsafe { rexpr.arm_result_mcx_raw(estate.ecxt(inner_ecxt).per_tuple_mcx()) };

        let opfamily = node.mergeFamilies[i];
        let collation = node.mergeCollations[i];
        let reversed = node.mergeReversals[i];
        let nulls_first = node.mergeNullsFirst[i];

        // Comparator resolve keys on (lefttype, righttype) like C: a cross-type clause resolves to
        // the BTORDER_PROC shim (live via mj_compare's per-tuple mcx).
        let (op_strategy, lefttype, righttype) =
            lsyscache::amop::get_op_opfamily_properties(op.opno, opfamily, false)?;
        types_error::elog_assert!(
            op_strategy == lsyscache::COMPARE_EQ,
            "cannot merge using non-equality operator {}",
            op.opno
        );
        let comparator =
            ::tuplesort::comparator_for_opfamily(opfamily, lefttype, righttype, collation)?;
        let ssup = SortSupport {
            ssup_collation: collation,
            ssup_reverse: reversed,
            ssup_nulls_first: nulls_first,
            ssup_attno: 0,
            comparator,
        };

        out.push(MergeJoinClause {
            lexpr,
            rexpr,
            ldatum: Datum::null(),
            rdatum: Datum::null(),
            lisnull: true,
            risnull: true,
            ssup,
        });
    }
    Ok(out)
}
