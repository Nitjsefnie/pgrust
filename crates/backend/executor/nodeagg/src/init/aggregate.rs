//! One aggregate at the start: its functions, its transition state and how that is advanced (nodeAgg.c).

use super::*;

/// The transition states of an Agg while it is initialized, each list by transno (`sorts` holds only those that sort).
pub(crate) struct Transitions<'mcx> {
    pub(crate) init: PgVec<'mcx, NullableDatum>,
    pub(crate) aggref: PgVec<'mcx, Option<AggrefNode<'mcx>>>,
    pub(crate) fnoid: PgVec<'mcx, Oid>,
    pub(crate) deserialfn: PgVec<'mcx, Oid>,
    pub(crate) typ: PgVec<'mcx, TransTyp>,
    pub(crate) sorts: PgVec<'mcx, PerTransSortData<'mcx>>,
    pub(crate) ordered: PgVec<'mcx, Option<AggOrderedSpec>>,
    pub(crate) shared: PgVec<'mcx, bool>,
}

impl<'mcx> Transitions<'mcx> {
    pub(crate) fn new(mcx: Mcx<'mcx>, n: usize) -> PgResult<Transitions<'mcx>> {
        fn filled<'mcx, T: Clone>(mcx: Mcx<'mcx>, n: usize, x: T) -> PgResult<PgVec<'mcx, T>> {
            let mut v = vec_with_capacity_in(mcx, n)?;
            v.resize(n, x);
            Ok(v)
        }
        Ok(Transitions {
            init: filled(mcx, n, NullableDatum::null())?,
            aggref: filled(mcx, n, None)?,
            fnoid: filled(mcx, n, 0)?,
            deserialfn: filled(mcx, n, 0)?,
            typ: filled(
                mcx,
                n,
                TransTyp {
                    len: 0,
                    byval: true,
                },
            )?,
            sorts: PgVec::new_in(mcx),
            ordered: filled(mcx, n, None)?,
            shared: filled(mcx, n, false)?,
        })
    }
}

/// One aggregate: its rights and functions, and its transition state unless another aggregate shares it.
pub(crate) fn init_aggregate<'mcx>(
    node: &Agg<'mcx>,
    estate: &mut EStateData<'mcx>,
    (tmpcontext, ps_ExprContext): (EcxtId, EcxtId),
    userid: Oid,
    agg: AggrefNode<'mcx>,
    tr: &mut Transitions<'mcx>,
) -> PgResult<PerAggData<'mcx>> {
    let mcx = estate.es_query_cxt;
    let params = estate.param_bind();
    let do_combine = node.aggsplit & AGGSPLITOP_COMBINE != 0;
    let skip_final = node.aggsplit & AGGSPLITOP_SKIPFINAL != 0;
    let do_serialize = node.aggsplit & AGGSPLITOP_SERIALIZE != 0;
    let do_deserialize = node.aggsplit & AGGSPLITOP_DESERIALIZE != 0;
    let (aggref_node, aggref) = agg;
    let aclresult = aclchk_seams::object_aclcheck::call(
        PROCEDURE_RELATION_ID,
        aggref.aggfnoid,
        userid,
        ACL_EXECUTE,
    )?;
    if aclresult != ACLCHECK_OK {
        return Err(agg_permission_denied(aggref.aggfnoid));
    }
    // ExecInitAgg (nodeAgg.c:3799): InvokeFunctionExecuteHook(aggfnoid).
    ::objectaccess::InvokeFunctionExecuteHook(aggref.aggfnoid)?;
    let shape = syscache_seams::lookup_pg_aggregate_shape::call(aggref.aggfnoid)?
        .ok_or_else(|| agg_lookup_failed(aggref.aggfnoid))?;
    let is_ordered_set = shape.aggkind != AGGKIND_NORMAL;
    debug_assert!(shape.aggkind == aggref.aggkind);
    if (!aggref.aggorder.is_nil() || !aggref.aggdistinct.is_nil()) && node.aggstrategy == AGG_HASHED
    {
        types_error::elog_error!(
            "ExecInitAgg (nodeAgg.c): DISTINCT/ORDER BY under AGG_HASHED cannot happen"
        );
    }
    let transtype = aggref.aggtranstype;
    assert!(
        transtype != 0,
        "Aggref.aggtranstype unset (planner must resolve it)"
    );
    let (translen, transbyval) = lsyscache::get_typlenbyval(transtype)?;

    const INTERNALOID: Oid = 2281;
    let mut serialfn_oid: Oid = 0;
    let mut deserialfn_oid: Oid = 0;
    if transtype == INTERNALOID {
        if do_serialize {
            assert!(
                skip_final,
                "serialization only valid when not running finalfn"
            );
            if shape.aggserialfn == 0 {
                return Err(Box::new(PgError::error(
                    "serialfunc not provided for serialization aggregation".to_string(),
                )));
            }
            serialfn_oid = shape.aggserialfn;
        }
        if do_deserialize {
            assert!(
                do_combine,
                "deserialization only valid when combining states"
            );
            if shape.aggdeserialfn == 0 {
                return Err(Box::new(PgError::error(
                    "deserialfunc not provided for deserialization aggregation".to_string(),
                )));
            }
            deserialfn_oid = shape.aggdeserialfn;
        }
    }
    let agg_owner = lookup_agg_owner(aggref.aggfnoid)?;
    let finalfn_oid = if skip_final { 0 } else { shape.aggfinalfn };
    if finalfn_oid != 0 {
        component_fn_aclcheck(finalfn_oid, agg_owner)?;
    }
    if serialfn_oid != 0 {
        component_fn_aclcheck(serialfn_oid, agg_owner)?;
    }
    if deserialfn_oid != 0 {
        component_fn_aclcheck(deserialfn_oid, agg_owner)?;
    }
    let serialfn = if serialfn_oid != 0 {
        Some(fmgr_core::fmgr_info(serialfn_oid)?)
    } else {
        None
    };

    let num_direct_args = aggref.aggdirectargs.len();
    let num_final_args = if shape.aggfinalextra {
        aggref.aggargtypes.len() as u16 + 1
    } else {
        num_direct_args as u16 + 1
    };
    let finalfn = if finalfn_oid != 0 {
        let mut flinfo = fmgr_core::fmgr_info(finalfn_oid)?;
        // build_aggregate_finalfn_expr's [transtype, input types..].
        let mut fnexpr_types: PgVec<'mcx, Oid> =
            vec_with_capacity_in(mcx, num_final_args as usize)?;
        fnexpr_types.push(aggref.aggtranstype);
        for t in aggref.aggargtypes.iter().take(num_final_args as usize - 1) {
            fnexpr_types.push(t);
        }
        // SAFETY: leaked into the query arena.
        let fnexpr_types: &'static [Oid] = unsafe { core::mem::transmute(fnexpr_types.leak()) };
        // C build_aggregate_finalfn_expr: the fake FuncExpr returns the aggregate result type.
        let carrier = ::mcx::alloc_leak_in(
            mcx,
            ::types_core::fmgr::AggFnArgTypes {
                rettype: aggref.aggtype,
                argtypes: fnexpr_types,
                variadic: false,
                stable: 0,
                inputcollid: aggref.inputcollid,
            },
        )?;
        // SAFETY: carrier is arena-backed for the query, see above.
        flinfo.fn_expr = Some(unsafe { ::types_core::fmgr::FnExprErased::from_node_ref(carrier) });
        Some(flinfo)
    } else {
        None
    };
    let (resulttype_len, _resulttype_byval) = lsyscache::get_typlenbyval(aggref.aggtype)?;

    let mut direct_args: PgVec<'mcx, PgBox<'mcx, ExprState<'mcx>>> = PgVec::new_in(mcx);
    for d in aggref.aggdirectargs.iter() {
        let mut es = ::executils::with_subplan_compile_env(estate, |env| {
            ::execexpr::exec_init_expr_subplans(mcx, Some(d), params, env)
        })?
        .expect("aggdirectargs cell is a non-NULL expression");
        // SAFETY: the ps_ExprContext outlives the program (same estate).
        unsafe { es.arm_result_mcx_raw(estate.ecxt(ps_ExprContext).per_tuple_mcx()) };
        direct_args.push(es);
    }

    let wide_fcinfo = if num_final_args as usize > MAX_FINAL_ARGS {
        Some(alloc_wide_fcinfo(mcx, aggref.inputcollid)?)
    } else {
        None
    };
    let transno = aggref.aggtransno as usize;
    let peragg = PerAggData {
        transno: transno as u32,
        aggref,
        trans_shared: false,
        finalfn,
        serialfn,
        num_final_args,
        agg_collation: aggref.inputcollid,
        resulttype_len,
        wide_fcinfo,
        direct_args,
    };
    let transfn_oid = if do_combine {
        if shape.aggcombinefn == 0 {
            return Err(Box::new(PgError::error(
                "combinefn not set for aggregate function".to_string(),
            )));
        }
        shape.aggcombinefn
    } else {
        shape.aggtransfn
    };
    match tr.aggref[transno] {
        // find_compatible_trans keys sharing on the transition state.
        Some((_, prev)) => {
            assert!(
                tr.fnoid[transno] == transfn_oid && prev.aggtranstype == aggref.aggtranstype,
                "shared transno with diverging transition state"
            );
            tr.shared[transno] = true;
        }
        None => {
            component_fn_aclcheck(transfn_oid, agg_owner)?;
            tr.aggref[transno] = Some((aggref_node, aggref));
            tr.fnoid[transno] = transfn_oid;
            tr.deserialfn[transno] = deserialfn_oid;
            tr.typ[transno] = TransTyp {
                len: translen,
                byval: transbyval,
            };
            // C build_pertrans_for_aggref: aggpresorted ORDER BY (no DISTINCT) runs as a plain
            // aggregate.
            if !is_ordered_set
                && (!aggref.aggorder.is_nil() || !aggref.aggdistinct.is_nil())
                && (!aggref.aggpresorted || !aggref.aggdistinct.is_nil())
            {
                let (mut ps, ospec) = init_pertrans_sort(
                    mcx,
                    aggref,
                    transno,
                    shape.aggtransfn,
                    aggref.inputcollid,
                    aggref.aggpresorted,
                )?;
                if let Some(eq) = ps.equalfn_multi.as_mut() {
                    // The DISTINCT dedup eq detoasts compressed by-ref
                    // args through the frame's result mcx; the drain
                    // resets tmpcontext per row (C: tmpcontext memory).
                    // SAFETY: the tmpcontext ExprContext outlives the
                    // program (same estate).
                    unsafe { eq.arm_result_mcx_raw(estate.ecxt(tmpcontext).per_tuple_mcx()) };
                }
                tr.sorts.push(ps);
                tr.ordered[transno] = Some(ospec);
            }
            let initval = syscache_seams::pg_aggregate_agginitval::call(mcx, aggref.aggfnoid)?
                .ok_or_else(|| agg_lookup_failed(aggref.aggfnoid))?;
            tr.init[transno] = match initval {
                None => NullableDatum::null(),
                Some(text) => NullableDatum {
                    value: get_agg_init_val(mcx, &text, transtype)?,
                    isnull: false,
                },
            };
            if do_combine {
                if fmgr_core::fmgr_info(transfn_oid)?.fn_strict && transtype == INTERNALOID {
                    return Err(Box::new(
                        PgError::error(
                            "combine function with transition type internal must not be \
                             declared STRICT"
                                .to_string(),
                        )
                        .with_sqlstate(::types_error::ERRCODE_INVALID_FUNCTION_DEFINITION),
                    ));
                }
            } else if tr.init[transno].isnull && fmgr_core::fmgr_info(transfn_oid)?.fn_strict {
                check_strict_trans_compat(aggref, transtype)?;
            }
        }
    }
    Ok(peragg)
}

/// ExecBuildAggTrans (execExpr.c:3718) runs a presorted DISTINCT entry's dedup + transition inside
/// the program, in transno order.
pub(crate) fn hook_presorted<'mcx>(
    mcx: Mcx<'mcx>,
    tr: &mut Transitions<'mcx>,
    agg_node: NonNull<AggStateNode>,
    pergroup_base: NonNull<AggPerGroup>,
    per_tuple: Mcx<'_>,
) -> PgResult<()> {
    let per_tuple = NonNull::from(per_tuple.context());
    {
        for ps in tr.sorts.iter_mut() {
            if !ps.presorted {
                continue;
            }
            let transno = ps.transno;
            let ctx = ::mcx::alloc_leak_in(
                mcx,
                PresortedCtx {
                    ps: NonNull::from(ps),
                    typ: tr.typ[transno],
                    agg_node,
                    pergroup_base,
                    per_tuple,
                    mcx,
                },
            )?;
            let spec = tr.ordered[transno]
                .as_mut()
                .expect("presorted DISTINCT entry has a spec");
            spec.presorted = Some(AggPresortedHook {
                ctx: NonNull::from(ctx).cast(),
                call: presorted_hook,
            });
        }
    }
    Ok(())
}

/// How each transition state is advanced, for ExecBuildAggTrans.
pub(crate) fn transition_specs<'mcx>(
    mcx: Mcx<'mcx>,
    tr: &Transitions<'mcx>,
    pergroup_base: NonNull<AggPerGroup>,
    do_combine: bool,
) -> PgResult<PgVec<'mcx, AggTransSpec<'mcx, 'mcx>>> {
    let mut specs: PgVec<'mcx, AggTransSpec<'mcx, 'mcx>> =
        vec_with_capacity_in(mcx, tr.fnoid.len())?;
    for transno in 0..tr.fnoid.len() {
        let (_, aggref) = tr.aggref[transno].expect("planner aggtransno numbering has gaps");
        // SAFETY: transno < tr.fnoid.len() elements of the once-allocated pergroup.
        let pg = unsafe { NonNull::new_unchecked(pergroup_base.as_ptr().add(transno)) };
        let is_ordered_set = aggref.aggkind != AGGKIND_NORMAL;
        let num_direct_args = if is_ordered_set {
            aggref.aggdirectargs.len()
        } else {
            0
        };
        let mut arg_types: PgVec<'mcx, Oid>;
        if do_combine {
            // aggcombinefn always has two arguments of aggtranstype.
            assert!(
                aggref.args.len() == 1 && tr.ordered[transno].is_none(),
                "combining Aggref has one arg and no DISTINCT/ORDER BY"
            );
            arg_types = vec_with_capacity_in(mcx, 2)?;
            arg_types.push(aggref.aggtranstype);
            arg_types.push(aggref.aggtranstype);
        } else {
            arg_types = vec_with_capacity_in(mcx, aggref.aggargtypes.len() - num_direct_args + 1)?;
            arg_types.push(aggref.aggtranstype);
            for t in aggref.aggargtypes.iter().skip(num_direct_args) {
                arg_types.push(t);
            }
        }
        let cur_agg =
            is_ordered_set.then(|| (NonNull::from(aggref).cast::<()>(), tr.shared[transno]));
        specs.push(AggTransSpec {
            transfn_oid: tr.fnoid[transno],
            deserialfn_oid: tr.deserialfn[transno],
            combine: do_combine,
            inputcollid: aggref.inputcollid,
            init_value_is_null: tr.init[transno].isnull,
            arg_types: arg_types.leak(),
            variadic: aggref.aggvariadic,
            args: &aggref.args,
            aggfilter: aggref.aggfilter,
            pergroup: pg,
            transtype_byval: tr.typ[transno].byval,
            transtype_len: tr.typ[transno].len,
            ordered: tr.ordered[transno],
            cur_agg,
        });
    }
    Ok(specs)
}
