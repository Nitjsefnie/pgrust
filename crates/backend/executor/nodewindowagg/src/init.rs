//! ExecInitWindowAgg (nodeWindowAgg.c).

mod collect;
pub(crate) use collect::*;

use super::*;

/// `ExecInitWindowAgg` minus child linkage: the caller (execProcnode's
/// T_WindowAgg arm) inits the outer child and passes its result type.
pub fn exec_init_window_agg<'mcx>(
    node: &'mcx WindowAgg<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
    outer_desc: &Rc<TupleDescData<'static>>,
    result_desc: Rc<TupleDescData<'static>>,
) -> PgResult<WindowAggStateData<'mcx>> {
    debug_assert!(eflags & (EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK) == 0);
    let mcx = estate.es_query_cxt;
    let frameOptions = node.frameOptions;

    debug_assert!(node.plan.qual.is_nil() || node.topWindow);

    let tmpcontext = estate.create_expr_context();
    let ps_ExprContext = estate.exec_assign_expr_context();
    let ps_ResultTupleSlot =
        estate.exec_init_extra_tuple_slot(Some(result_desc.clone()), TupleSlotKind::Virtual);

    let mut called: PgVec<'mcx, (Node<'mcx>, &'mcx WindowFunc<'mcx>)> = PgVec::new_in(mcx);
    for tle in node.plan.targetlist.iter() {
        collect_window_funcs(tle, &mut called)?;
    }
    // equal calls without a volatile function share one computation, the first's
    let mut wfuncs: PgVec<'mcx, (Node<'mcx>, &'mcx WindowFunc<'mcx>)> = PgVec::new_in(mcx);
    let mut wfuncnos: PgVec<'mcx, (Node<'mcx>, u32)> = vec_with_capacity_in(mcx, called.len())?;
    for &call in called.iter() {
        let earlier = wfuncs.iter().position(|w| types_nodes::equal(w.0, call.0));
        let at = match earlier {
            Some(at) if !clauses::contain_volatile_functions(call.0)? => at,
            _ => {
                wfuncs.push(call);
                wfuncs.len() - 1
            }
        };
        wfuncnos.push((call.0, at as u32));
    }
    let numfuncs = wfuncs.len();
    let mut default_frame = frameOptions == FRAMEOPTION_DEFAULTS;
    if default_frame {
        for &(_, wfunc) in wfuncs.iter() {
            if wfunc.winagg && safety_forced_moving_agg(wfunc.winfnoid)? {
                default_frame = false;
                break;
            }
        }
    }
    let userid = miscinit_seams::get_user_id::call();
    let params = estate.param_bind();

    let mut perfunc: PgVec<'mcx, PerFuncData<'mcx>> = PgVec::new_in(mcx);
    let mut agg_specs_args: PgVec<'mcx, NodeList<'mcx>> = PgVec::new_in(mcx);
    let mut agg_specs_filter: PgVec<'mcx, Option<Node<'mcx>>> = PgVec::new_in(mcx);
    let mut trans_init: PgVec<'mcx, NullableDatum> = PgVec::new_in(mcx);
    let mut trans_fnoid: PgVec<'mcx, Oid> = PgVec::new_in(mcx);
    let mut trans_collid: PgVec<'mcx, Oid> = PgVec::new_in(mcx);
    let mut trans_typlen: PgVec<'mcx, i16> = PgVec::new_in(mcx);
    let mut trans_byval: PgVec<'mcx, bool> = PgVec::new_in(mcx);
    let mut trans_argtypes: PgVec<'mcx, &'mcx [Oid]> = PgVec::new_in(mcx);
    let mut default_final: PgVec<'mcx, DefaultFinal> = PgVec::new_in(mcx);
    let mut peragg_wfuncno: PgVec<'mcx, u16> = PgVec::new_in(mcx);
    let mut peragg: PgVec<'mcx, PerAggData<'mcx>> = PgVec::new_in(mcx);
    let mut agg_node: Option<NonNull<AggStateNode>> = None;
    let saved_results =
        make_agg_state_node(mcx, mcx.context().new_child_wholesale("WindowAgg Results"))?;
    for &(_, wfunc) in wfuncs.iter() {
        if wfunc.winagg {
            agg_node = Some(make_agg_state_node(
                mcx,
                mcx.context().new_child_wholesale("WindowAgg Aggregates"),
            )?);
            break;
        }
    }

    for (wfuncno, &(wnode, wfunc)) in wfuncs.iter().enumerate() {
        if wfunc.winref != node.winref {
            types_error::elog_error!(
                "WindowFunc with winref {} assigned to WindowAgg with winref {}",
                wfunc.winref,
                node.winref
            );
        }
        let aclresult = aclchk_seams::object_aclcheck::call(
            PROCEDURE_RELATION_ID,
            wfunc.winfnoid,
            userid,
            ACL_EXECUTE,
        )?;
        if aclresult != ACLCHECK_OK {
            // ExecInitWindowAgg (nodeWindowAgg.c:2708): aclcheck_error over
            // get_func_name, so the message names the function.
            let name = lsyscache::get_func_name(mcx, wfunc.winfnoid)?;
            aclchk_seams::aclcheck_error::call(
                aclresult,
                ::types_nodes::parsenodes::ObjectType::OBJECT_FUNCTION as i32,
                name.as_ref().map(|n| n.as_str()).unwrap_or(""),
            )?;
        }
        // ExecInitWindowAgg (nodeWindowAgg.c:2710): InvokeFunctionExecuteHook.
        ::objectaccess::InvokeFunctionExecuteHook(wfunc.winfnoid)?;

        let mut argstates: PgVec<'mcx, PgBox<'mcx, ExprState<'mcx>>> = PgVec::new_in(mcx);
        let mut arg1_stable = false;
        let mut flinfo = None;
        let kind = if wfunc.winagg {
            let aggno = agg_specs_args.len() as u16;
            if default_frame {
                agg_specs_filter.push(wfunc.aggfilter);
                initialize_peragg_default(
                    mcx,
                    wfunc,
                    &mut agg_specs_args,
                    &mut trans_init,
                    &mut trans_fnoid,
                    &mut trans_collid,
                    &mut trans_typlen,
                    &mut trans_byval,
                    &mut trans_argtypes,
                    &mut default_final,
                )?;
            } else {
                peragg.push(::executils::with_subplan_compile_env(estate, |env| {
                    initialize_peragg_framed(
                        mcx,
                        wnode,
                        wfunc,
                        frameOptions,
                        wfuncno as u16,
                        params,
                        agg_node.expect("winagg implies agg_node"),
                        env,
                    )
                })?);
                {
                    let pa = peragg.last_mut().expect("just pushed");
                    for st in pa
                        .argstates
                        .iter_mut()
                        .chain(pa.filterstate.as_mut().map(|b| &mut *b))
                    {
                        // C evaluates framed-agg args and FILTER in the
                        // tmpcontext per-tuple memory; by-ref results ride
                        // the armed result mcx.
                        // SAFETY: the tmpcontext ExprContext outlives the
                        // programs (same estate).
                        unsafe { st.arm_result_mcx_raw(estate.ecxt(tmpcontext).per_tuple_mcx()) };
                    }
                }
                agg_specs_args.push(NodeList::nil());
                agg_specs_filter.push(None);
            }
            peragg_wfuncno.push(wfuncno as u16);
            WfKind::PlainAgg { aggno }
        } else {
            let kind = match wfkind_for(mcx, wfunc.winfnoid)? {
                Some(k) => k,
                None => {
                    // ExecInitWindowAgg (nodeWindowAgg.c:2746): fmgr_info_cxt +
                    // fmgr_info_set_expr((Node *) wfunc); eval_windowfunction
                    // then calls it with every argument slot NULL.
                    if wfunc.args.len() > ::types_core::FUNC_MAX_ARGS {
                        return Err(too_many_window_fn_arguments());
                    }
                    let mut f = fmgr_core::fmgr_info(wfunc.winfnoid)?;
                    f.fn_expr = Some(::execexpr::erase_fn_expr(mcx, wnode)?);
                    flinfo = Some(f);
                    WfKind::Generic {
                        collation: wfunc.inputcollid,
                    }
                }
            };
            argstates = ::executils::with_subplan_compile_env(estate, |env| {
                build_argstates(mcx, &wfunc.args, params, env)
            })?;
            for st in argstates.iter_mut() {
                // eval_windowfunction (nodeWindowAgg.c:1040) runs WinGetFuncArg*
                // under ps_ExprContext's per-tuple memory: by-ref arg results
                // must outlive the tmpcontext resets of later functions.
                // SAFETY: the ExprContext outlives the programs (same estate).
                unsafe { st.arm_result_mcx_raw(estate.ecxt(ps_ExprContext).per_tuple_mcx()) };
            }
            if wfunc.args.len() >= 2 {
                arg1_stable = arg_is_stable(wfunc.args.nth(1));
            }
            kind
        };
        let (resulttype_len, resulttype_byval) = lsyscache::get_typlenbyval(wfunc.wintype)?;
        perfunc.push(PerFuncData {
            kind,
            wfuncno: wfuncno as u16,
            readptr: -1,
            markptr: -1,
            markpos: 0,
            rank: 0,
            ntile: 0,
            rows_per_bucket: 0,
            boundary: 0,
            remainder: 0,
            arg1_stable,
            argstates,
            flinfo,
            resulttype_len,
            resulttype_byval,
        });
    }
    let numaggs = agg_specs_args.len();

    let mut pergroup: PgVec<'mcx, AggPerGroup> = vec_with_capacity_in(mcx, numaggs)?;
    ::mcx::pgvec_resize(
        &mut pergroup,
        numaggs,
        AggPerGroup {
            trans_value: Datum::null(),
            trans_value_is_null: true,
            no_trans_value: true,
        },
    )?;
    let pergroup_base = NonNull::new(pergroup.as_mut_ptr()).unwrap();

    let (agg_values_base, agg_nulls_base) = {
        let ecxt = estate.ecxt_mut(ps_ExprContext);
        ::mcx::pgvec_resize(&mut ecxt.ecxt_aggvalues, numfuncs, Datum::null())?;
        ::mcx::pgvec_resize(&mut ecxt.ecxt_aggnulls, numfuncs, true)?;
        (
            NonNull::new(ecxt.ecxt_aggvalues.as_mut_ptr()).unwrap(),
            NonNull::new(ecxt.ecxt_aggnulls.as_mut_ptr()).unwrap(),
        )
    };

    let evaltrans = if default_frame && numaggs > 0 {
        let mut specs: PgVec<'mcx, AggTransSpec<'_, 'mcx>> = vec_with_capacity_in(mcx, numaggs)?;
        for aggno in 0..numaggs {
            // SAFETY: aggno < numaggs elements of the once-allocated pergroup.
            let pg = unsafe { NonNull::new_unchecked(pergroup_base.as_ptr().add(aggno)) };
            specs.push(AggTransSpec {
                combine: false,
                deserialfn_oid: 0,
                transfn_oid: trans_fnoid[aggno],
                inputcollid: trans_collid[aggno],
                init_value_is_null: trans_init[aggno].isnull,
                arg_types: trans_argtypes[aggno],
                variadic: false,
                args: &agg_specs_args[aggno],
                aggfilter: agg_specs_filter[aggno],
                pergroup: pg,
                ordered: None,
                cur_agg: None,
                transtype_byval: trans_byval[aggno],
                transtype_len: trans_typlen[aggno],
            });
        }
        // C arms fcinfo->context with the WindowAggState; the AggStateNode
        // stands in (AggCheckCallContext accepts both).
        let fm = Some(agg_node.expect("aggs imply agg_node").cast());
        let mut et = ::executils::with_subplan_compile_env(estate, |env| {
            ::execexpr::exec_build_agg_trans_subplans(mcx, &specs, fm, params, env)
        })?;
        // C invokes transfns in the tmpcontext per-tuple memory; by-ref call
        // results ride the armed result mcx there (nodeAgg precedent).
        // SAFETY: the tmpcontext ExprContext outlives the program (same estate).
        unsafe { et.arm_result_mcx_raw(estate.ecxt(tmpcontext).per_tuple_mcx()) };
        Some(et)
    } else {
        None
    };

    let bind = AggBind {
        values: agg_values_base,
        nulls: agg_nulls_base,
        naggs: numfuncs as u32,
        grouping: None,
        win: None,
    };
    let proj = ::executils::with_subplan_compile_env(estate, |env| {
        ::execexpr::exec_build_window_projection_info_subplans(
            mcx,
            &node.plan.targetlist,
            None,
            WinBind {
                agg: bind,
                wfuncnos: &wfuncnos,
            },
            params,
            env,
        )
    })?;

    let part_eq = build_eq(
        mcx,
        outer_desc,
        node.partNumCols,
        node.partColIdx,
        node.partOperators,
        node.partCollations,
    )?;
    let mut ord_eq = build_eq(
        mcx,
        outer_desc,
        node.ordNumCols,
        node.ordColIdx,
        node.ordOperators,
        node.ordCollations,
    )?;
    let mut part_eq = part_eq;
    for eq in [part_eq.as_mut(), ord_eq.as_mut()].into_iter().flatten() {
        // Boundary/peer eqs detoast compressed by-ref keys through the
        // frame's result mcx; C runs both in tmpcontext per-tuple memory
        // (ExecQualAndReset).
        // SAFETY: the tmpcontext ExprContext outlives the programs (same
        // estate).
        unsafe { eq.arm_result_mcx_raw(estate.ecxt(tmpcontext).per_tuple_mcx()) };
    }

    let mk_slot = || {
        exectuples::make_tuple_table_slot(
            mcx,
            TupleSlotKind::MinimalTuple,
            Some(outer_desc.clone()),
        )
    };
    let scan_slot = mk_slot();
    let first_part_slot = mk_slot();
    let first_part_mcx = make_owned_context(mcx, mcx.context().new_child("WindowAgg First Part"))?;
    let agg_row_slot = mk_slot();
    let temp_slot_1 = mk_slot();
    let temp_slot_2 = mk_slot();
    let framehead_slot = mk_slot();
    let frametail_slot = mk_slot();
    let mut agg_saved: PgVec<'mcx, NullableDatum> = vec_with_capacity_in(mcx, numaggs)?;
    agg_saved.resize(numaggs, NullableDatum::null());

    let start_offset_state = ::executils::with_subplan_compile_env(estate, |env| {
        ::execexpr::exec_init_expr_subplans(mcx, node.startOffset, params, env)
    })?;
    let end_offset_state = ::executils::with_subplan_compile_env(estate, |env| {
        ::execexpr::exec_init_expr_subplans(mcx, node.endOffset, params, env)
    })?;
    let (start_offset_typlen, start_offset_byval) = match node.startOffset {
        Some(off) => lsyscache::get_typlenbyval(expr_type(off))?,
        None => (0, true),
    };
    let (end_offset_typlen, end_offset_byval) = match node.endOffset {
        Some(off) => lsyscache::get_typlenbyval(expr_type(off))?,
        None => (0, true),
    };
    let runcondition = exec_init_qual(mcx, &node.runCondition, params)?;
    let qual = exec_init_qual(mcx, &node.plan.qual, params)?;
    let start_in_range = if node.startInRangeFunc != 0 {
        Some(fmgr_core::fmgr_info(node.startInRangeFunc)?)
    } else {
        None
    };
    let end_in_range = if node.endInRangeFunc != 0 {
        Some(fmgr_core::fmgr_info(node.endInRangeFunc)?)
    } else {
        None
    };

    Ok(WindowAggStateData {
        plan: node,
        frameOptions,
        default_frame,
        instr_idx: None,
        ps_ExprContext,
        tmpcontext,
        ps_ResultTupleDesc: Some(result_desc),
        ps_ResultTupleSlot,
        proj,
        part_eq,
        ord_eq,
        buffer: None,
        scan_slot,
        first_part_slot,
        first_part_mcx,
        first_part_valid: false,
        agg_row_slot,
        agg_row_valid: false,
        temp_slot_1,
        temp_slot_2,
        framehead_slot,
        frametail_slot,
        perfunc,
        evaltrans,
        trans_init,
        trans_typlen,
        trans_byval,
        default_final,
        agg_node,
        saved_results,
        _pergroup: pergroup,
        pergroup_base,
        peragg_wfuncno,
        peragg,
        agg_saved,
        agg_readptr: -1,
        agg_markptr: -1,
        agg_markpos: 0,
        agg_mark_active: false,
        agg_values_base,
        agg_nulls_base,
        numaggs,
        currentpos: 0,
        frameheadpos: 0,
        frametailpos: 0,
        framehead_valid: false,
        frametail_valid: false,
        framehead_ptr: -1,
        frametail_ptr: -1,
        currentgroup: 0,
        frameheadgroup: 0,
        frametailgroup: 0,
        groupheadpos: 0,
        grouptailpos: -1,
        grouptail_valid: false,
        grouptail_ptr: -1,
        aggregatedbase: 0,
        aggregatedupto: 0,
        spooled_rows: 0,
        start_offset_state,
        end_offset_state,
        start_offset_value: Datum::null(),
        end_offset_value: Datum::null(),
        start_offset_typlen,
        start_offset_byval,
        end_offset_typlen,
        end_offset_byval,
        start_in_range,
        end_in_range,
        runcondition,
        qual,
        use_pass_through: !node.topWindow || node.partNumCols > 0,
        top_window: node.topWindow,
        all_first: true,
        partition_spooled: false,
        more_partitions: false,
        next_partition: true,
        status: WaStatus::Run,
    })
}

pub(super) fn build_eq<'mcx>(
    mcx: ::mcx::Mcx<'mcx>,
    desc: &Rc<TupleDescData<'static>>,
    num_cols: i32,
    col_idx: &[i16],
    operators: &[Oid],
    collations: &[Oid],
) -> PgResult<Option<PgBox<'mcx, ExprState<'mcx>>>> {
    if num_cols == 0 {
        return Ok(None);
    }
    debug_assert!(col_idx.len() == num_cols as usize);
    let mut eqfuncoids: PgVec<'mcx, Oid> = vec_with_capacity_in(mcx, num_cols as usize)?;
    for &op in operators {
        eqfuncoids.push(lsyscache::get_opcode(op)?);
    }
    Ok(Some(exec_build_grouping_equal(
        mcx,
        desc,
        desc,
        col_idx,
        &eqfuncoids,
        collations,
    )?))
}
