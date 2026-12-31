//! Set-returning functions of a select list (execSRF.c).

use super::*;

/// `ExecProjectSRF` (nodeProjectSet.c): true iff a row was stored.
pub(crate) fn exec_project_srf<'mcx>(
    node: &mut LaneProjectSet<'_, 'mcx>,
    estate: &mut EStateData<'mcx>,
    continuing: bool,
) -> PgResult<bool> {
    let ecxt = node
        .base
        .ps_ExprContext
        .expect("ProjectSetState without ExprContext");
    let result = node
        .base
        .ps_ResultTupleSlot
        .expect("ProjectSetState without result slot");
    let query_mcx = estate.es_query_cxt;
    let per_tuple: NonNull<MemoryContext> =
        NonNull::from(estate.ecxt(ecxt).per_tuple_mcx().context());
    *node.pending = false;
    {
        let rslot = estate.slot_mut(result);
        exectuples::exec_clear_tuple(rslot, query_mcx);
    }
    let mut hasresult = false;
    let n = node.elems.len();
    for i in 0..n {
        // SAFETY: the ExprContext lives in the estate for the whole query.
        let per_tuple = unsafe { per_tuple.as_ref() }.mcx();
        let (value, isnull) = match &mut node.elems[i] {
            Elem::Srf(srf) => {
                if continuing && node.elemdone[i] == ExprDoneCond::ExprEndResult {
                    (Datum::null(), true)
                } else {
                    let (v, vnull, isdone) =
                        exec_make_function_result_set(srf, estate, ecxt, per_tuple, query_mcx)?;
                    node.elemdone[i] = isdone;
                    if isdone != ExprDoneCond::ExprEndResult {
                        hasresult = true;
                    }
                    if isdone == ExprDoneCond::ExprMultipleResult {
                        *node.pending = true;
                    }
                    (v, vnull)
                }
            }
            Elem::Scalar(state) => {
                let nd = eval_in_ecxt(state, estate, ecxt, Some(per_tuple))?;
                node.elemdone[i] = ExprDoneCond::ExprSingleResult;
                (nd.value, nd.isnull)
            }
        };
        let rslot = estate.slot_mut(result);
        let base = rslot.base_mut();
        base.tts_values[i] = value;
        base.tts_isnull[i] = isnull;
    }
    if hasresult {
        let rslot = estate.slot_mut(result);
        exectuples::exec_store_virtual_tuple(rslot);
    }
    Ok(hasresult)
}

impl SrfElem<'_> {
    /// `ExecReleaseTuplestoreResult`: a slot made from one call's row type goes with that call's rows.
    pub(crate) fn release_store(&mut self) {
        self.result_store = None;
        if self.result_desc.is_none() {
            self.result_slot = None;
        }
    }
}

// C's "restart:" store-read leg: pop the next materialized row, or clear the
// exhausted store.
pub(crate) fn read_result_store<'mcx>(
    srf: &mut SrfElem<'mcx>,
    per_tuple: Mcx<'_>,
    query_mcx: Mcx<'mcx>,
) -> PgResult<(Datum, bool, ExprDoneCond)> {
    let store = srf.result_store.as_mut().expect("caller checked");
    let slot = srf
        .result_slot
        .as_mut()
        .expect("materialize SRF result without a resolved result tupdesc");
    if store.gettupleslot(true, false, slot, query_mcx)? {
        if srf.returns_tuple {
            let d = ::exectuples::exec_fetch_slot_heap_tuple_datum(slot, query_mcx, per_tuple)?;
            Ok((d, false, ExprDoneCond::ExprMultipleResult))
        } else {
            let mut isnull = false;
            let d = ::exectuples::slot_getattr(slot, 1, &mut isnull);
            Ok((d, isnull, ExprDoneCond::ExprMultipleResult))
        }
    } else {
        srf.release_store();
        Ok((Datum::null(), true, ExprDoneCond::ExprEndResult))
    }
}

/// `ExecMakeFunctionResultSet` (execSRF.c).
pub(crate) fn exec_make_function_result_set<'mcx>(
    srf: &mut SrfElem<'mcx>,
    estate: &mut EStateData<'mcx>,
    ecxt: EcxtId,
    per_tuple: Mcx<'_>,
    query_mcx: Mcx<'mcx>,
) -> PgResult<(Datum, bool, ExprDoneCond)> {
    // C execSRF.c:514 (ExecMakeFunctionResultSet).
    stack_depth_core::check_stack_depth()?;
    if srf.result_store.is_some() {
        return read_result_store(srf, per_tuple, query_mcx);
    }

    if !srf.args_valid {
        for i in 0..srf.args.len() {
            let nd = eval_in_ecxt(&mut srf.args[i], estate, ecxt, None)?;
            if nd.isnull {
                srf.fcinfo.set_arg_null(i);
            } else {
                srf.fcinfo.set_arg(i, nd.value);
            }
        }
    } else {
        srf.args_valid = false;
    }

    if srf.flinfo.fn_strict && srf.fcinfo.has_null_args() {
        // Strict SRF with a NULL argument: an empty set.
        return Ok((Datum::null(), true, ExprDoneCond::ExprEndResult));
    }

    // SAFETY: Rc keeps the desc image stable while the rsinfo aliases it for
    // this call.
    srf.rsinfo.expectedDesc = srf
        .result_desc
        .as_ref()
        .map(|d| NonNull::from(&**d).cast::<core::ffi::c_void>());
    // SAFETY: re-armed before every invoke; the per-tuple context outlives
    // the call and its result is consumed before the next reset.
    unsafe { srf.fcinfo.set_result_mcx(per_tuple) };
    // C: pgstat_init_function_usage's `pgstat_track_functions <= fn_stats`
    // early-out, hoisted to the caller as the crate's API requires.
    let fcu = if srf.flinfo.fn_stats < TRACK_FUNC_ALL
        && ::pgstat::function::pgstat_track_functions() > srf.flinfo.fn_stats as i32
    {
        Some(::pgstat::function::pgstat_init_function_usage(
            srf.flinfo.fn_oid,
        )?)
    } else {
        None
    };
    srf.fcinfo.isnull = false;
    srf.rsinfo.returnMode = SetFunctionReturnMode::ValuePerCall;
    srf.rsinfo.isDone = ExprDoneCond::ExprSingleResult;
    // Arm resultinfo LAST, after every direct rsinfo field write above.
    srf.fcinfo.resultinfo = srf.rsinfo.as_fmnode_ptr();
    let result = srf.flinfo.invoke(&mut srf.fcinfo)?;
    if let Some(fcu) = &fcu {
        ::pgstat::function::pgstat_end_function_usage(
            fcu,
            srf.rsinfo.isDone != ExprDoneCond::ExprMultipleResult,
        );
    }

    match srf.rsinfo.returnMode {
        SetFunctionReturnMode::ValuePerCall => {
            let isdone = srf.rsinfo.isDone;
            if isdone == ExprDoneCond::ExprMultipleResult {
                if !srf.flinfo.fn_retset {
                    return Err(value_per_call_violated());
                }
                srf.args_valid = true;
            }
            Ok((result, srf.fcinfo.isnull, isdone))
        }
        SetFunctionReturnMode::Materialize => {
            if srf.rsinfo.isDone != ExprDoneCond::ExprSingleResult || !srf.flinfo.fn_retset {
                return Err(materialize_violated());
            }
            match srf.rsinfo.setResult.take() {
                Some(set_result) => {
                    let mut store = *set_result
                        .downcast::<::tuplestore::Tuplestore>()
                        .expect("rsinfo.setResult downcasts to Tuplestore");
                    store.rescan()?;
                    srf.result_store = Some(store);
                    if let Some(set_desc) = srf.rsinfo.setDesc {
                        // SAFETY: setDesc contract — live for this call.
                        let src =
                            unsafe { set_desc.cast::<::types_tuple::TupleDescData<'_>>().as_ref() };
                        if let Some(expected) = srf.result_desc.as_ref() {
                            tupledesc_match(expected, src)?;
                        }
                    }
                    // C: a RECORD SRF's read slot comes from rsinfo.setDesc.
                    if srf.result_slot.is_none() {
                        let Some(set_desc) = srf.rsinfo.setDesc else {
                            return Err(setof_record_not_accepted());
                        };
                        // SAFETY: setDesc contract — live for this call; the
                        // copy owns its storage in the query context.
                        let src =
                            unsafe { set_desc.cast::<::types_tuple::TupleDescData<'_>>().as_ref() };
                        let d = Rc::new(::tupdesc::CreateTupleDescCopy(query_mcx, src)?);
                        srf.result_slot = Some(::exectuples::make_tuple_table_slot(
                            query_mcx,
                            TupleSlotKind::MinimalTuple,
                            Some(d),
                        ));
                    }
                    read_result_store(srf, per_tuple, query_mcx)
                }
                None => Ok((Datum::null(), true, ExprDoneCond::ExprEndResult)),
            }
        }
    }
}

#[track_caller]
#[cold]
#[inline(never)]
pub(crate) fn setof_record_not_accepted() -> Box<PgError> {
    Box::new(
        PgError::error(
            "function returning setof record called in context that cannot accept type record",
        )
        .with_sqlstate(ERRCODE_FEATURE_NOT_SUPPORTED),
    )
}

pub(crate) fn init_sexpr_acl(mcx: Mcx<'_>, foid: types_core::Oid) -> PgResult<()> {
    const PROCEDURE_RELATION_ID: types_core::Oid = 1255;
    const ACL_EXECUTE: u64 = 1 << 7;
    const ACLCHECK_OK: i32 = 0;
    let userid = miscinit_seams::get_user_id::call();
    let aclresult =
        aclchk_seams::object_aclcheck::call(PROCEDURE_RELATION_ID, foid, userid, ACL_EXECUTE)?;
    if aclresult != ACLCHECK_OK {
        let name = lsyscache::get_func_name(mcx, foid)?;
        let name = name.as_ref().map(|n| n.as_str()).unwrap_or("(unknown)");
        return Err(Box::new(
            PgError::error(format!("permission denied for function {name}"))
                .with_sqlstate(ERRCODE_INSUFFICIENT_PRIVILEGE),
        ));
    }
    Ok(())
}

pub(crate) fn too_many_args() -> Box<PgError> {
    Box::new(
        PgError::error(format!(
            "cannot pass more than {} arguments to a function",
            types_core::FUNC_MAX_ARGS
        ))
        .with_sqlstate(ERRCODE_TOO_MANY_ARGUMENTS),
    )
}

pub(crate) fn tupledesc_mismatch(detail: String) -> Box<PgError> {
    Box::new(
        PgError::error("function return row and query-specified return row do not match")
            .with_sqlstate(ERRCODE_DATATYPE_MISMATCH)
            .with_detail(detail),
    )
}

pub(crate) fn tupledesc_match(
    dst_tupdesc: &::types_tuple::TupleDescData<'_>,
    src_tupdesc: &::types_tuple::TupleDescData<'_>,
) -> PgResult<()> {
    if dst_tupdesc.natts != src_tupdesc.natts {
        let (s, d) = (src_tupdesc.natts, dst_tupdesc.natts);
        let noun = if s == 1 { "attribute" } else { "attributes" };
        return Err(tupledesc_mismatch(format!(
            "Returned row contains {s} {noun}, but query expects {d}."
        )));
    }
    for i in 0..dst_tupdesc.natts as usize {
        let dattr = &dst_tupdesc.attrs[i];
        let sattr = &src_tupdesc.attrs[i];
        if ::coerce::IsBinaryCoercible(sattr.atttypid, dattr.atttypid)? {
            continue;
        }
        if !dattr.attisdropped {
            return Err(tupledesc_mismatch(format!(
                "Returned type {} at ordinal position {}, but query expects {}.",
                ::format_type::format_type_be(sattr.atttypid)?,
                i + 1,
                ::format_type::format_type_be(dattr.atttypid)?,
            )));
        }
        if dattr.attlen != sattr.attlen || dattr.attalign != sattr.attalign {
            return Err(tupledesc_mismatch(format!(
                "Physical storage mismatch on dropped attribute at ordinal position {}.",
                i + 1
            )));
        }
    }
    Ok(())
}

#[track_caller]
#[cold]
#[inline(never)]
pub(crate) fn materialize_violated() -> Box<PgError> {
    Box::new(
        PgError::error("table-function protocol for materialize mode was not followed")
            .with_sqlstate(ERRCODE_E_R_I_E_SRF_PROTOCOL_VIOLATED),
    )
}

#[track_caller]
#[cold]
#[inline(never)]
pub(crate) fn value_per_call_violated() -> Box<PgError> {
    Box::new(
        PgError::error("table-function protocol for value-per-call mode was not followed")
            .with_sqlstate(ERRCODE_E_R_I_E_SRF_PROTOCOL_VIOLATED),
    )
}
