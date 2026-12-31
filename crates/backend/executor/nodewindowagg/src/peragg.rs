//! The aggregates of a window at the start (nodeWindowAgg.c, initialize_peragg).

use super::*;

// GetAggInitVal (nodeWindowAgg.c keeps its own copy, as nodeAgg.c does): initval text through the
// transtype's typinput.
pub(super) fn get_agg_init_val(mcx: ::mcx::Mcx<'_>, text: &str, transtype: Oid) -> PgResult<Datum> {
    let (typinput, typioparam) = lsyscache::getTypeInputInfo(transtype)?;
    let mut flinfo = fmgr_core::fmgr_info(typinput)?;
    let cstr = std::ffi::CString::new(text).expect("agginitval text contains an interior NUL");
    let d = ::types_fmgr::input_function_call(&mut flinfo, Some(&cstr), typioparam, -1, mcx)?;
    let (typlen, typbyval) = lsyscache::get_typlenbyval(transtype)?;
    if typbyval {
        Ok(d)
    } else {
        // SAFETY: non-null by-ref in-function result, live until flinfo drops.
        unsafe { ::execexpr::agg_datum_copy(mcx, d, typlen) }
    }
}

// resolve_aggregate_transtype (parse_agg.c): a polymorphic declared
// transtype resolves against the call's actual input types.
pub(super) fn resolve_aggregate_transtype<'mcx>(
    mcx: ::mcx::Mcx<'mcx>,
    aggfuncid: Oid,
    aggtranstype: Oid,
    args: &NodeList<'mcx>,
) -> PgResult<Oid> {
    if !coerce::IsPolymorphicType(aggtranstype) {
        return Ok(aggtranstype);
    }
    let (_rettype, mut declared) = lsyscache::get_func_signature(mcx, aggfuncid)?;
    debug_assert!(declared.len() <= args.len());
    let mut actual: PgVec<'mcx, Oid> = vec_with_capacity_in(mcx, args.len())?;
    for a in args.iter() {
        actual.push(expr_type(a));
    }
    let n = declared.len();
    coerce::enforce_generic_type_consistency(&actual[..n], &mut declared[..n], aggtranstype, false)
}

// C build_aggregate_transfn_expr/build_aggregate_finalfn_expr + fmgr_info_set_expr: arg types
// [transtype, inputs...] ride fn_expr as the AggFnArgTypes carrier.
pub(super) fn erased_agg_argtypes<'mcx>(
    mcx: ::mcx::Mcx<'mcx>,
    rettype: Oid,
    transtype: Oid,
    inputcollid: Oid,
    args: &NodeList<'mcx>,
) -> PgResult<::types_core::fmgr::FnExprErased> {
    let mut argtypes: PgVec<'mcx, Oid> = vec_with_capacity_in(mcx, args.len() + 1)?;
    argtypes.push(transtype);
    for a in args.iter() {
        argtypes.push(expr_type(a));
    }
    // SAFETY: arena-backed for the query; the carrier FmgrInfos die with the
    // plan they serve (execexpr's ExecBuildAggTrans precedent).
    let leaked: &'static [Oid] = unsafe { core::mem::transmute(argtypes.leak()) };
    let carrier = ::mcx::alloc_leak_in(
        mcx,
        ::types_core::fmgr::AggFnArgTypes {
            rettype,
            argtypes: leaked,
            variadic: false,
            stable: 0,
            inputcollid,
        },
    )?;
    // SAFETY: as above.
    Ok(unsafe { ::types_core::fmgr::FnExprErased::from_node_ref(carrier) })
}

// initialize_peragg (nodeWindowAgg.c), default-frame slice (nodeAgg precedent).
#[allow(clippy::too_many_arguments)]
pub(super) fn initialize_peragg_default<'mcx>(
    mcx: ::mcx::Mcx<'mcx>,
    wfunc: &'mcx WindowFunc<'mcx>,
    agg_specs_args: &mut PgVec<'mcx, NodeList<'mcx>>,
    trans_init: &mut PgVec<'mcx, NullableDatum>,
    trans_fnoid: &mut PgVec<'mcx, Oid>,
    trans_collid: &mut PgVec<'mcx, Oid>,
    trans_typlen: &mut PgVec<'mcx, i16>,
    trans_byval: &mut PgVec<'mcx, bool>,
    trans_argtypes: &mut PgVec<'mcx, &'mcx [Oid]>,
    default_final: &mut PgVec<'mcx, DefaultFinal>,
) -> PgResult<()> {
    let shape = syscache_seams::lookup_pg_aggregate_shape::call(wfunc.winfnoid)?
        .ok_or_else(|| wfunc_lookup_failed(wfunc.winfnoid))?;
    if shape.aggkind != AGGKIND_NORMAL {
        panic!(
            "initialize_peragg (nodeWindowAgg.c): ordered-set/hypothetical aggkind {} \
             cannot be a window aggregate",
            shape.aggkind
        );
    }
    check_window_agg_arity(wfunc)?;
    // C's use_ma_code tree collapses under the pinned default-frame head.
    debug_assert!(!safety_forced_moving_agg(wfunc.winfnoid)?);
    // Check that aggregate owner has permission to call component fns.
    {
        let agg_owner = syscache_seams::lookup_pg_proc_secdef::call(wfunc.winfnoid)?
            .ok_or_else(|| {
                Box::new(PgError::error(format!(
                    "cache lookup failed for function {}",
                    wfunc.winfnoid
                )))
            })?
            .proowner;
        component_fn_aclcheck(mcx, shape.aggtransfn, agg_owner)?;
        if shape.aggfinalfn != 0 {
            component_fn_aclcheck(mcx, shape.aggfinalfn, agg_owner)?;
        }
    }
    if shape.aggfinalmodify != AGGMODIFY_READ_ONLY {
        return Err(wfunc_not_window_capable(mcx, wfunc.winfnoid)?);
    }
    let transtype =
        resolve_aggregate_transtype(mcx, wfunc.winfnoid, shape.aggtranstype, &wfunc.args)?;
    let (translen, byval) = lsyscache::get_typlenbyval(transtype)?;
    trans_typlen.push(translen);
    trans_byval.push(byval);
    {
        let mut at: PgVec<'mcx, Oid> = vec_with_capacity_in(mcx, wfunc.args.len() + 1)?;
        at.push(transtype);
        for a in wfunc.args.iter() {
            at.push(expr_type(a));
        }
        trans_argtypes.push(at.leak());
    }
    let finalfn = if shape.aggfinalfn != 0 {
        let mut f = fmgr_core::fmgr_info(shape.aggfinalfn)?;
        f.fn_expr = Some(erased_agg_argtypes(
            mcx,
            wfunc.wintype,
            transtype,
            wfunc.inputcollid,
            &wfunc.args,
        )?);
        Some(f)
    } else {
        None
    };
    let num_final_args = if shape.aggfinalextra {
        wfunc.args.len() as u16 + 1
    } else {
        1
    };
    let (resulttype_len, resulttype_byval) = lsyscache::get_typlenbyval(wfunc.wintype)?;
    default_final.push(DefaultFinal {
        finalfn,
        num_final_args,
        agg_collation: wfunc.inputcollid,
        resulttype_len,
        resulttype_byval,
        trans_typlen: translen,
    });
    let initval = syscache_seams::pg_aggregate_agginitval::call(mcx, wfunc.winfnoid)?
        .ok_or_else(|| wfunc_lookup_failed(wfunc.winfnoid))?;
    // C's IsBinaryCoercible guard for strict transfn + NULL initval: the
    // first input value seeds the transValue, so it must be coercible.
    if initval.is_none() && fmgr_core::fmgr_info(shape.aggtransfn)?.fn_strict {
        let first_type = wfunc.args.first().map(expr_type);
        if first_type.is_none() || !coerce::IsBinaryCoercible(first_type.unwrap(), transtype)? {
            return Err(wfunc_incompatible_trans_type(wfunc.winfnoid));
        }
    }
    trans_init.push(match initval {
        None => NullableDatum::null(),
        Some(text) => NullableDatum {
            value: get_agg_init_val(mcx, &text, transtype)?,
            isnull: false,
        },
    });
    trans_fnoid.push(shape.aggtransfn);
    trans_collid.push(wfunc.inputcollid);

    // WindowFunc args are bare exprs.
    let mut args = NodeList::nil();
    for (i, arg) in wfunc.args.iter().enumerate() {
        args.lappend(
            mcx,
            Node::mk_target_entry(mcx, arg, (i + 1) as i16, None, false)?,
        )?;
    }
    agg_specs_args.push(args);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn initialize_peragg_framed<'mcx>(
    mcx: ::mcx::Mcx<'mcx>,
    wnode: Node<'mcx>,
    wfunc: &'mcx WindowFunc<'mcx>,
    frame_options: i32,
    wfuncno: u16,
    params: ::execexpr::ParamBind<'mcx>,
    shared_agg_state: NonNull<AggStateNode>,
    sub: Option<::execexpr::SubplanCompileEnv>,
) -> PgResult<PerAggData<'mcx>> {
    let shape = syscache_seams::lookup_pg_aggregate_shape::call(wfunc.winfnoid)?
        .ok_or_else(|| wfunc_lookup_failed(wfunc.winfnoid))?;
    if shape.aggkind != AGGKIND_NORMAL {
        panic!(
            "initialize_peragg (nodeWindowAgg.c): ordered-set/hypothetical aggkind {} \
             cannot be a window aggregate",
            shape.aggkind
        );
    }
    check_window_agg_arity(wfunc)?;
    let use_ma_code = if shape.aggminvtransfn == 0 {
        false
    } else if shape.aggmfinalmodify == AGGMODIFY_READ_ONLY
        && shape.aggfinalmodify != AGGMODIFY_READ_ONLY
    {
        true
    } else if frame_options & FRAMEOPTION_START_UNBOUNDED_PRECEDING != 0 {
        false
    } else if ::clauses::contain_volatile_functions(wnode)? {
        // C checks the whole WindowFunc: args, FILTER, and run condition.
        false
    } else {
        // initialize_peragg (nodeWindowAgg.c:2959): subplans might contain
        // volatile functions, or be nonrepeatable (syncscan).
        !::clauses::contain_subplans(wnode)?
    };
    let (transfn_oid, invtransfn_oid, finalfn_oid, finalextra, finalmodify, aggtranstype, minit) =
        if use_ma_code {
            (
                shape.aggmtransfn,
                shape.aggminvtransfn,
                shape.aggmfinalfn,
                shape.aggmfinalextra,
                shape.aggmfinalmodify,
                shape.aggmtranstype,
                true,
            )
        } else {
            (
                shape.aggtransfn,
                0,
                shape.aggfinalfn,
                shape.aggfinalextra,
                shape.aggfinalmodify,
                shape.aggtranstype,
                false,
            )
        };
    // Check that aggregate owner has permission to call component fns.
    {
        let agg_owner = syscache_seams::lookup_pg_proc_secdef::call(wfunc.winfnoid)?
            .ok_or_else(|| {
                Box::new(PgError::error(format!(
                    "cache lookup failed for function {}",
                    wfunc.winfnoid
                )))
            })?
            .proowner;
        component_fn_aclcheck(mcx, transfn_oid, agg_owner)?;
        if invtransfn_oid != 0 {
            component_fn_aclcheck(mcx, invtransfn_oid, agg_owner)?;
        }
        if finalfn_oid != 0 {
            component_fn_aclcheck(mcx, finalfn_oid, agg_owner)?;
        }
    }
    if finalmodify != AGGMODIFY_READ_ONLY {
        return Err(wfunc_not_window_capable(mcx, wfunc.winfnoid)?);
    }
    let initval = if minit {
        syscache_seams::pg_aggregate_aggminitval::call(mcx, wfunc.winfnoid)?
    } else {
        syscache_seams::pg_aggregate_agginitval::call(mcx, wfunc.winfnoid)?
    }
    .ok_or_else(|| wfunc_lookup_failed(wfunc.winfnoid))?;

    let aggtranstype = resolve_aggregate_transtype(mcx, wfunc.winfnoid, aggtranstype, &wfunc.args)?;
    let (trans_typlen, trans_byval) = lsyscache::get_typlenbyval(aggtranstype)?;
    let mut kernel;
    let fn_strict;
    let init_value;
    let mut finalfn = None;
    let mut has_inverse = invtransfn_oid != 0;
    let mut strictness_mismatch = false;
    match (transfn_oid, invtransfn_oid) {
        // The specialised kernel stands in for the catalog's {0,0}-seeded int[24]_avg_accum[_inv] +
        // int2int4_sum.
        (F_INT2_AVG_ACCUM, F_INT2_AVG_ACCUM_INV) | (F_INT4_AVG_ACCUM, F_INT4_AVG_ACCUM_INV)
            if finalfn_oid == F_INT2INT4_SUM
                && initval.as_ref().map(|s| s.as_str()) == Some("{0,0}") =>
        {
            kernel = AggKernel::MovingIntSum {
                int2: transfn_oid == F_INT2_AVG_ACCUM,
            };
            fn_strict = true;
            has_inverse = true;
            init_value = NullableDatum {
                value: Datum::null(),
                isnull: false,
            };
        }
        (t, 0) => {
            if finalfn_oid != 0 {
                finalfn = Some(fmgr_core::fmgr_info(finalfn_oid)?);
            }
            let transfn = fmgr_core::fmgr_info(t)?;
            fn_strict = transfn.fn_strict;
            kernel = AggKernel::Generic { transfn };
            init_value = match initval {
                Some(ref text) => NullableDatum {
                    value: get_agg_init_val(mcx, text.as_str(), aggtranstype)?,
                    isnull: false,
                },
                None => NullableDatum::null(),
            };
        }
        (t, inv) => {
            if finalfn_oid != 0 {
                finalfn = Some(fmgr_core::fmgr_info(finalfn_oid)?);
            }
            let transfn = fmgr_core::fmgr_info(t)?;
            let invtransfn = fmgr_core::fmgr_info(inv)?;
            // nodeWindowAgg.c:3116 checks input/transition compatibility
            // before the strictness mismatch (below).
            strictness_mismatch = transfn.fn_strict != invtransfn.fn_strict;
            fn_strict = transfn.fn_strict;
            kernel = AggKernel::MovingByVal {
                transfn,
                invtransfn,
            };
            init_value = match initval {
                Some(ref text) => NullableDatum {
                    value: get_agg_init_val(mcx, text.as_str(), aggtranstype)?,
                    isnull: false,
                },
                None => NullableDatum::null(),
            };
        }
    }
    let erased = erased_agg_argtypes(
        mcx,
        aggtranstype,
        aggtranstype,
        wfunc.inputcollid,
        &wfunc.args,
    )?;
    match &mut kernel {
        AggKernel::Generic { transfn } => transfn.fn_expr = Some(erased),
        AggKernel::MovingByVal {
            transfn,
            invtransfn,
        } => {
            transfn.fn_expr = Some(erased);
            invtransfn.fn_expr = Some(erased);
        }
        AggKernel::MovingIntSum { .. } => {}
    }
    if let Some(f) = finalfn.as_mut() {
        f.fn_expr = Some(erased_agg_argtypes(
            mcx,
            wfunc.wintype,
            aggtranstype,
            wfunc.inputcollid,
            &wfunc.args,
        )?);
    }
    let num_final_args = if finalextra {
        wfunc.args.len() as u16 + 1
    } else {
        1
    };
    let (resulttype_len, resulttype_byval) = lsyscache::get_typlenbyval(wfunc.wintype)?;
    // C gives each moving aggregate a private aggcontext (independent restart resets).
    let (agg_state, private_ctx) = if use_ma_code {
        (
            make_agg_state_node(mcx, mcx.context().new_child_wholesale("WindowAgg Per Agg"))?,
            true,
        )
    } else {
        (shared_agg_state, false)
    };
    // C's IsBinaryCoercible guard for strict transfn + NULL initval: the
    // first input value seeds the transValue, so it must be coercible.
    if fn_strict && init_value.isnull {
        let first_type = wfunc.args.first().map(expr_type);
        if first_type.is_none() || !coerce::IsBinaryCoercible(first_type.unwrap(), aggtranstype)? {
            return Err(wfunc_incompatible_trans_type(wfunc.winfnoid));
        }
    }
    if strictness_mismatch {
        return Err(wfunc_strictness_mismatch());
    }

    Ok(PerAggData {
        wfuncno,
        num_arguments: wfunc.args.len() as i16,
        win_collation: wfunc.inputcollid,
        kernel,
        fn_strict,
        has_inverse,
        finalfn,
        num_final_args,
        resulttype_len,
        resulttype_byval,
        trans_typlen,
        trans_byval,
        agg_state,
        private_ctx,
        argstates: build_argstates(mcx, &wfunc.args, params, sub)?,
        filterstate: match wfunc.aggfilter {
            Some(f) => Some(
                ::execexpr::exec_init_expr_subplans(mcx, Some(f), params, sub)?
                    .expect("filter ExprState"),
            ),
            None => None,
        },
        init_value,
        trans_value: init_value,
        trans_count: 0,
        int_sum: Int8TransState::default(),
        result_value: NullableDatum::null(),
        restart: false,
    })
}
