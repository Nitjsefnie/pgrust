//! SubPlans of an expression at the start (nodeSubplan.c, ExecInitSubPlan).

use super::*;

pub(crate) unsafe fn drop_subplan_expr_state(p: NonNull<()>) {
    // SAFETY: p was leaked by exec_init_sub_plan_expr; runs once at
    // standard_executor_end (droppy hash tables must not forget-on-reset).
    unsafe { core::ptr::drop_in_place(p.cast::<SubPlanExprState<'_>>().as_ptr()) };
}

/// The [`executils::SubplanInitHook`]/`SubplanCompileEnv.init` impl:
/// `ExecInitSubPlan` (nodeSubplan.c), regular-SubPlan arm.
///
/// # Safety
/// `estate_p` is the live estate the expression is being compiled for, with
/// no aliasing borrows during the call; `node` comes from its plan tree.
pub(crate) unsafe fn subplan_expr_init_hook(
    estate_p: NonNull<()>,
    node: Node<'_>,
    agg: Option<::execexpr::AggBind>,
    // a MERGE's action, for merge_action(): no write runs here
    _merge: Option<::execexpr::MergeActionCell>,
) -> PgResult<NonNull<()>> {
    // SAFETY: caller contract; the erased lifetime is the estate's own.
    let estate = unsafe { &mut *estate_p.cast::<EStateData<'_>>().as_ptr() };
    let node = unsafe { core::mem::transmute::<Node<'_>, Node<'_>>(node) };
    exec_init_sub_plan_expr(node.as_sub_plan().expect("SubPlan node"), estate, agg)
}

pub(crate) fn exec_init_sub_plan_expr<'mcx>(
    subplan: &SubPlan<'mcx>,
    estate: &mut EStateData<'mcx>,
    agg: Option<::execexpr::AggBind>,
) -> PgResult<NonNull<()>> {
    let mcx = estate.es_query_cxt;
    // nodeSubplan.c:80 (ExecSubPlan's sanity check, raised once at init here rather than per evaluation).
    if !subplan.setParam.is_nil() && subplan.subLinkType != SubLinkType::MULTIEXPR_SUBLINK {
        return Err(Box::new(PgError::error(
            "cannot set parent params from subquery",
        )));
    }
    let cell = estate
        .es_subplanstates
        .get((subplan.plan_id - 1) as usize)
        .unwrap_or_else(|| {
            types_error::elog_error!(
                "subplan \"{}\" was not initialized",
                subplan.plan_name.unwrap_or("?")
            )
        })
        .0;
    check_subplan_initialized(cell, subplan)?;
    let plan = estate
        .es_plannedstmt
        .expect("es_plannedstmt set before plan init")
        .subplans
        .nth((subplan.plan_id - 1) as usize)
        .expect("initialized subplan has a plan cell");

    if !matches!(
        subplan.subLinkType,
        SubLinkType::EXISTS_SUBLINK
            | SubLinkType::EXPR_SUBLINK
            | SubLinkType::ANY_SUBLINK
            | SubLinkType::ALL_SUBLINK
            | SubLinkType::ARRAY_SUBLINK
            | SubLinkType::ROWCOMPARE_SUBLINK
            | SubLinkType::MULTIEXPR_SUBLINK
    ) {
        panic!(
            "ExecInitSubPlan (nodeSubplan.c): {:?} expression SubPlan not ported",
            subplan.subLinkType
        );
    }
    let params = estate.param_bind();
    let nested_rtable = ::executils::subplan_env_rtable(estate);
    let nested_env = ::execexpr::SubplanCompileEnv {
        estate: NonNull::from(&mut *estate).cast(),
        init: Some(subplan_expr_init_hook),
        agg,
        rtable: Some(nested_rtable),
        parent_subplan_tlist: None,
        errpos: Some(::executils::executor_errposition_erased),
    };
    let testexpr = ::execexpr::exec_init_expr_subplans_agg(
        mcx,
        subplan.testexpr,
        params,
        Some(nested_env),
        agg,
    )?;

    let mut par_param: PgVec<'mcx, i32> = PgVec::new_in(mcx);
    par_param.extend(subplan.parParam.iter());
    let mut param_ids: PgVec<'mcx, i32> = PgVec::new_in(mcx);
    param_ids.extend(subplan.paramIds.iter());
    let mut set_param: PgVec<'mcx, i32> = PgVec::new_in(mcx);
    set_param.extend(subplan.setParam.iter());

    let hashed = if subplan.useHashTable {
        Some(init_hashed_state(subplan, estate, params, agg)?)
    } else {
        None
    };

    let array_ctx = if subplan.subLinkType == SubLinkType::ARRAY_SUBLINK {
        Some(mcx.context().new_child_bump("Subplan Array Context"))
    } else {
        None
    };
    let boxed = ::mcx::alloc_in(
        mcx,
        SubPlanExprState {
            sub_link_type: subplan.subLinkType,
            first_col_type: subplan.firstColType,
            par_param,
            param_ids,
            set_param,
            chg_param: Bitmapset::empty(),
            plan,
            ps_cell: cell.cast(),
            testexpr,
            cur_buf: PgVec::new_in(mcx),
            array_ctx,
            hashed,
        },
    )?;
    let raw: NonNull<SubPlanExprState<'mcx>> = NonNull::from(&*PgBox::leak(boxed));
    estate
        .es_subplan_expr_states
        .push((raw.cast(), drop_subplan_expr_state));
    Ok(raw.cast())
}

pub(crate) fn init_hashed_state<'mcx>(
    subplan: &SubPlan<'mcx>,
    estate: &mut EStateData<'mcx>,
    params: ::execexpr::ParamBind<'mcx>,
    agg: Option<::execexpr::AggBind>,
) -> PgResult<HashedSubPlanState<'mcx>> {
    let mcx = estate.es_query_cxt;
    let testexpr = subplan.testexpr.expect("hashed SubPlan has a testexpr");
    let mut oplist: PgVec<'mcx, Node<'mcx>> = PgVec::new_in(mcx);
    if testexpr.node_tag() == NodeTag::T_OpExpr {
        oplist.push(testexpr);
    } else if let Some(b) = testexpr.as_bool_expr() {
        debug_assert!(b.boolop == ::types_nodes::primnodes::BoolExprType::AND_EXPR);
        oplist.extend(b.args.iter());
    } else {
        // nodeSubplan.c:935: elog(ERROR, "unrecognized testexpr type: %d").
        return Err(Box::new(PgError::error(format!(
            "unrecognized testexpr type: {}",
            testexpr.node_tag() as u16
        ))));
    }

    let ncols = oplist.len();
    let mut key_col_idx: PgVec<'mcx, i16> = PgVec::new_in(mcx);
    let mut tab_eq_funcoids: PgVec<'mcx, ::types_core::Oid> = PgVec::new_in(mcx);
    let mut tab_hash_funcs: PgVec<'mcx, ::types_core::Oid> = PgVec::new_in(mcx);
    let mut tab_collations: PgVec<'mcx, ::types_core::Oid> = PgVec::new_in(mcx);
    let mut cur_eq_funcs: PgVec<'mcx, FmgrInfo> = PgVec::new_in(mcx);
    let mut lhs_hash_funcs: PgVec<'mcx, FmgrInfo> = PgVec::new_in(mcx);
    let mut cross_type = false;
    let mut lefttlist = NodeList::nil();
    let mut righttlist = NodeList::nil();

    for (i, op_node) in oplist.iter().enumerate() {
        let opexpr = op_node
            .as_op_expr()
            .expect("hashable testexpr arm is an OpExpr");
        debug_assert_eq!(opexpr.args.len(), 2);
        let larg = opexpr.args.nth(0);
        let rarg = opexpr.args.nth(1);
        lefttlist.lappend(
            mcx,
            Node::mk(
                mcx,
                TargetEntry {
                    expr: larg,
                    resno: (i + 1) as i16,
                    resname: None,
                    ressortgroupref: 0,
                    resorigtbl: 0,
                    resorigcol: 0,
                    resjunk: false,
                },
            )?,
        )?;
        righttlist.lappend(
            mcx,
            Node::mk(
                mcx,
                TargetEntry {
                    expr: rarg,
                    resno: (i + 1) as i16,
                    resname: None,
                    ressortgroupref: 0,
                    resorigtbl: 0,
                    resorigcol: 0,
                    resjunk: false,
                },
            )?,
        )?;

        let mut flinfo = fmgr_core::fmgr_info(opexpr.opfuncid)?;
        flinfo.fn_expr = Some(::execexpr::erase_fn_expr(mcx, *op_node)?);
        cur_eq_funcs.push(flinfo);

        // nodeSubplan.c:986 get_compatible_hash_operators(opno, NULL, &rhs)
        // and :995 get_op_hash_functions: both lookup failures are
        // elog(ERROR) (catchable XX000), never a backend crash.
        let Some((_, rhs_eq_oper)) =
            lsyscache::get_compatible_hash_operators(opexpr.opno, false, true)?
        else {
            return Err(Box::new(PgError::error(format!(
                "could not find compatible hash operator for operator {}",
                opexpr.opno
            ))));
        };
        tab_eq_funcoids.push(lsyscache::get_opcode(rhs_eq_oper)?);
        let Some((left_hashfn, right_hashfn)) = lsyscache::get_op_hash_functions(opexpr.opno)?
        else {
            return Err(Box::new(PgError::error(format!(
                "could not find hash function for hash operator {}",
                opexpr.opno
            ))));
        };
        lhs_hash_funcs.push(fmgr_core::fmgr_info(left_hashfn)?);
        tab_hash_funcs.push(right_hashfn);
        tab_collations.push(opexpr.inputcollid);
        key_col_idx.push((i + 1) as i16);
        if left_hashfn != right_hashfn || ::execexpr::expr_type(larg) != ::execexpr::expr_type(rarg)
        {
            cross_type = true;
        }
    }
    debug_assert_eq!(key_col_idx.len(), ncols);

    let desc_left = ::execscan::exec_type_from_tl(mcx, &lefttlist)?;
    let desc_right = ::execscan::exec_type_from_tl(mcx, &righttlist)?;
    let lhs_slot = estate.exec_init_extra_tuple_slot(Some(desc_left), TupleSlotKind::Virtual);
    let rhs_slot =
        estate.exec_init_extra_tuple_slot(Some(desc_right.clone()), TupleSlotKind::Virtual);
    let probe_slot = exectuples::make_tuple_table_slot(
        mcx,
        TupleSlotKind::MinimalTuple,
        Some(desc_right.clone()),
    );

    let nested_rtable = ::executils::subplan_env_rtable(estate);
    let nested_env = ::execexpr::SubplanCompileEnv {
        estate: NonNull::from(&mut *estate).cast(),
        init: Some(subplan_expr_init_hook),
        agg,
        rtable: Some(nested_rtable),
        parent_subplan_tlist: None,
        errpos: Some(::executils::executor_errposition_erased),
    };
    let proj_left = match agg {
        Some(a) => ::execexpr::exec_build_agg_projection_info_subplans(
            mcx,
            &lefttlist,
            None,
            a,
            params,
            Some(nested_env),
        )?,
        None => ::execexpr::exec_build_projection_info_subplans(
            mcx,
            &lefttlist,
            None,
            params,
            Some(nested_env),
        )?,
    };
    let proj_right = ::execexpr::exec_build_projection_info(mcx, &righttlist, None, params)?;

    Ok(HashedSubPlanState {
        cross_type,
        lhs_hash_funcs,
        unknown_eq_false: subplan.unknownEqFalse,
        built: false,
        havehashrows: false,
        havenullrows: false,
        hashtable: None,
        hashnulls: None,
        table_ctx: mcx.context().new_child_bump("Subplan HashTable Context"),
        hashtempcxt: mcx
            .context()
            .new_child_bump("Subplan HashTable Temp Context"),
        key_col_idx,
        tab_eq_funcoids,
        tab_hash_funcs,
        tab_collations,
        cur_eq_funcs,
        proj_left,
        proj_right,
        lhs_slot,
        rhs_slot,
        desc_right,
        probe_slot,
    })
}
