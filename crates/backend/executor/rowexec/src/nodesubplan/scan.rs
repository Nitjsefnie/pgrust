//! A SubPlan run again for each outer row (nodeSubplan.c, ExecScanSubPlan).

use super::*;

pub(crate) fn exec_scan_sub_plan<'mcx>(
    sstate: &mut SubPlanExprState<'mcx>,
    estate: &mut EStateData<'mcx>,
    ecxt: EcxtId,
    outer: Option<&mut SlotData<'mcx>>,
) -> PgResult<NullableDatum> {
    // SAFETY: es_query_cxt-lifetime cell; exclusive by the take-out protocol.
    let cell = unsafe { &mut *sstate.ps_cell.as_ptr() };
    let mut ps = cell
        .take()
        .unwrap_or_else(|| panic!("recursive subplan execution (nodeSubplan.c)"));
    let result = scan_sub_plan_loop(sstate, &mut ps, estate, ecxt, outer);
    *cell = Some(ps);
    result
}

pub(crate) fn eval_expr_nested_subplans<'mcx>(
    state: &mut ExprState<'mcx>,
    estate: &mut EStateData<'mcx>,
    ecxt: EcxtId,
    mut outer: Option<&mut SlotData<'mcx>>,
) -> PgResult<NullableDatum> {
    let mut resume: Option<::execexpr::Resume> = None;
    loop {
        let outcome = {
            let r = resume.take();
            let state = &mut *state;
            with_eval_slots_outer(
                estate,
                ecxt,
                None,
                outer.as_deref_mut(),
                move |slots, _, _| ::execexpr::exec_eval_expr_outcome(state, slots, r),
            )?
        };
        match outcome {
            ::execexpr::EvalOutcome::Done(nd) => return Ok(nd),
            ::execexpr::EvalOutcome::Suspended(s) => {
                let v = match s.kind {
                    // SAFETY: the suspension's sstate was installed by subplan_expr_init_hook on
                    // this estate (nested env).
                    ::execexpr::SuspendKind::SubPlan(ss) => {
                        unsafe { subplan_expr_eval_hook(ss, estate, ecxt, outer.as_deref_mut()) }?
                    }
                    // Pending initplan: run it on demand (C ExecEvalParamExec
                    // -> ExecSetParamPlan), then re-execute the fetch.
                    ::execexpr::SuspendKind::ParamExec(pid) => {
                        ::executils::exec_set_param_plan(estate, pid)?;
                        NullableDatum::null()
                    }
                };
                resume = Some(s.resume_with(v));
            }
        }
    }
}

pub(crate) fn project_lhs_nested_subplans<'mcx>(
    proj: &mut ExprState<'mcx>,
    estate: &mut EStateData<'mcx>,
    ecxt: EcxtId,
    lhs_slot: ExecSlotId,
    mut outer: Option<&mut SlotData<'mcx>>,
) -> PgResult<()> {
    let mcx = estate.es_query_cxt;
    // SAFETY: the per-tuple context object outlives the plan (reset-only).
    unsafe { proj.arm_result_mcx_raw(estate.ecxt(ecxt).per_tuple_mcx()) };
    exectuples::exec_clear_tuple(estate.slot_mut(lhs_slot), mcx);
    let mut resume: Option<::execexpr::Resume> = None;
    loop {
        let suspended = {
            let r = resume.take();
            let proj = &mut *proj;
            with_eval_slots_outer(
                estate,
                ecxt,
                Some(lhs_slot),
                outer.as_deref_mut(),
                move |slots, rslot, _| {
                    ::execexpr::exec_project_outcome(proj, slots, rslot.expect("lhs slot"), r)
                },
            )?
        };
        match suspended {
            None => {
                exectuples::exec_store_virtual_tuple(estate.slot_mut(lhs_slot));
                return Ok(());
            }
            Some(s) => {
                let v = match s.kind {
                    // SAFETY: as eval_expr_nested_subplans.
                    ::execexpr::SuspendKind::SubPlan(ss) => {
                        unsafe { subplan_expr_eval_hook(ss, estate, ecxt, outer.as_deref_mut()) }?
                    }
                    ::execexpr::SuspendKind::ParamExec(pid) => {
                        ::executils::exec_set_param_plan(estate, pid)?;
                        NullableDatum::null()
                    }
                };
                resume = Some(s.resume_with(v));
            }
        }
    }
}

pub(crate) fn scan_sub_plan_loop<'mcx>(
    sstate: &mut SubPlanExprState<'mcx>,
    ps: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
    ecxt: EcxtId,
    mut outer: Option<&mut SlotData<'mcx>>,
) -> PgResult<NullableDatum> {
    let mcx = estate.es_query_cxt;
    let link = sstate.sub_link_type;
    if let Some(te) = sstate.testexpr.as_deref_mut() {
        // C evaluates the testexpr in ecxt_per_tuple_memory (RowExpr allocs).
        // SAFETY: the ExprContext outlives the plan (reset-only).
        unsafe { te.arm_result_mcx_raw(estate.ecxt(ecxt).per_tuple_mcx()) };
    }
    // ExecScanSubPlan: parParam ids join the accumulated chgParam before the rescan.
    let mut chg = core::mem::replace(&mut sstate.chg_param, Bitmapset::empty());
    for &id in sstate.par_param.iter() {
        chg.add_member(mcx, id)?;
    }
    let r = if chg.is_empty() {
        crate::execami::exec_re_scan(ps, estate)
    } else {
        crate::execami::exec_re_scan_with_chg(ps, sstate.plan, estate, &chg)
    };
    chg.clear();
    if !sstate.chg_param.is_empty() {
        chg.add_members(mcx, &sstate.chg_param)?;
    }
    sstate.chg_param = chg;
    r?;

    if link == SubLinkType::ARRAY_SUBLINK {
        return scan_array_sub_plan(sstate, ps, estate);
    }
    let mut found = false;
    let mut result = NullableDatum {
        value: Datum::from_bool(link == SubLinkType::ALL_SUBLINK),
        isnull: false,
    };

    while let Some(slot_id) = exec_proc_node(ps, estate)? {
        match link {
            SubLinkType::EXISTS_SUBLINK => {
                found = true;
                result = NullableDatum {
                    value: Datum::from_bool(true),
                    isnull: false,
                };
                break;
            }
            SubLinkType::EXPR_SUBLINK => {
                if found {
                    return Err(too_many_rows("ExecScanSubPlan"));
                }
                found = true;
                result = store_expr_result(sstate, estate, slot_id)?;
            }
            SubLinkType::MULTIEXPR_SUBLINK => {
                if found {
                    return Err(too_many_rows("ExecScanSubPlan"));
                }
                found = true;
                store_multiexpr_params(sstate, estate, slot_id)?;
            }
            SubLinkType::ROWCOMPARE_SUBLINK => {
                if found {
                    return Err(too_many_rows("ExecScanSubPlan"));
                }
                found = true;
                load_param_ids(sstate, estate, slot_id);
                // Testexpr pending-initplan params run lazily at first fetch inside the nested pump
                // (C ExecEvalParamExec).
                let testexpr = sstate
                    .testexpr
                    .as_deref_mut()
                    .expect("ROWCOMPARE SubPlan has a testexpr");
                result = eval_expr_nested_subplans(testexpr, estate, ecxt, outer.as_deref_mut())?;
            }
            SubLinkType::ANY_SUBLINK | SubLinkType::ALL_SUBLINK => {
                found = true;
                load_param_ids(sstate, estate, slot_id);
                // As ROWCOMPARE: pending initplans run lazily at first
                // fetch inside the nested pump (C ExecEvalParamExec).
                let testexpr = sstate
                    .testexpr
                    .as_deref_mut()
                    .expect("ANY/ALL SubPlan has a testexpr");
                let row = eval_expr_nested_subplans(testexpr, estate, ecxt, outer.as_deref_mut())?;
                if link == SubLinkType::ANY_SUBLINK {
                    if row.isnull {
                        result.isnull = true;
                    } else if row.value.as_bool() {
                        result = NullableDatum {
                            value: Datum::from_bool(true),
                            isnull: false,
                        };
                        break;
                    }
                } else if row.isnull {
                    result.isnull = true;
                } else if !row.value.as_bool() {
                    result = NullableDatum {
                        value: Datum::from_bool(false),
                        isnull: false,
                    };
                    break;
                }
            }
            other => unreachable!("{other:?} SubPlan is loud at init"),
        }
    }

    if !found
        && matches!(
            link,
            SubLinkType::EXPR_SUBLINK | SubLinkType::ROWCOMPARE_SUBLINK
        )
    {
        result = NullableDatum::null();
    }
    if !found && link == SubLinkType::MULTIEXPR_SUBLINK {
        for &pid in sstate.set_param.iter() {
            let prm = &mut estate.es_param_exec_vals[pid as usize];
            debug_assert!(!prm.exec_plan);
            prm.value = Datum::null();
            prm.isnull = true;
        }
    }
    Ok(result)
}

// The MULTIEXPR leg of ExecScanSubPlan: push the single result row's columns out to the setParams.
pub(crate) fn store_multiexpr_params<'mcx>(
    sstate: &mut SubPlanExprState<'mcx>,
    estate: &mut EStateData<'mcx>,
    slot_id: ::executils::ExecSlotId,
) -> PgResult<()> {
    let ncols = sstate.set_param.len();
    let mut total = 0usize;
    for col in 0..ncols {
        let slot = estate.slot_mut(slot_id);
        let (attlen, attbyval) = attr_len_byval(slot, col);
        let mut isnull = false;
        let v = exectuples::slot_getattr(slot, col as i32 + 1, &mut isnull);
        if !isnull && !attbyval {
            total = align8(total) + datum_image_size(v, attlen);
        }
    }
    sstate.cur_buf.clear();
    sstate
        .cur_buf
        .try_reserve(total)
        .map_err(|_| estate.es_query_cxt.oom(total))?;
    let mut off = 0usize;
    for col in 0..ncols {
        let (v, isnull, attlen, attbyval) = {
            let slot = estate.slot_mut(slot_id);
            let (attlen, attbyval) = attr_len_byval(slot, col);
            let mut isnull = false;
            let v = exectuples::slot_getattr(slot, col as i32 + 1, &mut isnull);
            (v, isnull, attlen, attbyval)
        };
        let value = if isnull || attbyval {
            v
        } else {
            let size = datum_image_size(v, attlen);
            off = align8(off);
            debug_assert!(off + size <= total);
            // SAFETY: capacity reserved above.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    v.as_usize() as *const u8,
                    sstate.cur_buf.as_mut_ptr().add(off),
                    size,
                );
            }
            let out = Datum::from_usize(sstate.cur_buf.as_ptr() as usize + off);
            off += size;
            out
        };
        let prm = &mut estate.es_param_exec_vals[sstate.set_param[col] as usize];
        debug_assert!(!prm.exec_plan);
        prm.value = value;
        prm.isnull = isnull;
    }
    // SAFETY: the first `off` bytes were written above (off == total unless trailing columns were
    // null/byval).
    unsafe { sstate.cur_buf.set_len(off) };
    Ok(())
}

pub(crate) fn attr_len_byval(slot: &SlotData<'_>, col: usize) -> (i16, bool) {
    let desc = slot
        .base()
        .tts_tupleDescriptor
        .as_ref()
        .expect("subplan result slot has a descriptor");
    (desc.attrs[col].attlen, desc.attrs[col].attbyval)
}

pub(crate) fn align8(n: usize) -> usize {
    (n + 7) & !7
}

// datumGetSize (datum.c) for a non-null by-ref datum.
pub(crate) fn datum_image_size(value: Datum_crate::Datum, attlen: i16) -> usize {
    let p = value.as_usize() as *const u8;
    debug_assert!(!p.is_null());
    match attlen {
        -1 => {
            // SAFETY: non-null by-ref varlena datum, readable through its header.
            unsafe {
                assert!(
                    !::types_tuple::varatt::varatt_is_external_expanded(p),
                    "nodeSubplan.c: expanded varlena subplan result — \
                     expanded-object flatten arm has no producers"
                );
                ::types_tuple::varatt::varsize_any(p)
            }
        }
        -2 => {
            let mut n = 0usize;
            // SAFETY: non-null NUL-terminated cstring datum.
            while unsafe { *p.add(n) } != 0 {
                n += 1;
            }
            n + 1
        }
        l => {
            debug_assert!(l > 0);
            l as usize
        }
    }
}

pub(crate) fn scan_array_sub_plan<'mcx>(
    sstate: &mut SubPlanExprState<'mcx>,
    ps: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<NullableDatum> {
    let first_col_type = sstate.first_col_type;
    sstate
        .array_ctx
        .as_mut()
        .expect("ARRAY scratch context")
        .reset();
    {
        let SubPlanExprState {
            array_ctx, cur_buf, ..
        } = &mut *sstate;
        let amcx = array_ctx.as_ref().expect("ARRAY scratch context").mcx();
        let mut astate = ::arrayfuncs::build::init_array_result_any(amcx, first_col_type, true)?;
        while let Some(slot_id) = exec_proc_node(ps, estate)? {
            let mut disnull = false;
            let dvalue = exectuples::slot_getattr(estate.slot_mut(slot_id), 1, &mut disnull);
            astate = ::arrayfuncs::build::accum_array_result_any(
                amcx,
                Some(astate),
                dvalue,
                disnull,
                first_col_type,
            )?;
        }
        let bytes = ::arrayfuncs::build::make_array_result_any(amcx, &astate)?;
        cur_buf.clear();
        cur_buf
            .try_reserve(bytes.len())
            .map_err(|_| estate.es_query_cxt.oom(bytes.len()))?;
        // SAFETY: reserved capacity written, then length set.
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), cur_buf.as_mut_ptr(), bytes.len());
            cur_buf.set_len(bytes.len());
        }
    }
    Ok(NullableDatum {
        value: Datum::from_usize(sstate.cur_buf.as_ptr() as usize),
        isnull: false,
    })
}

pub(crate) fn load_param_ids<'mcx>(
    sstate: &SubPlanExprState<'mcx>,
    estate: &mut EStateData<'mcx>,
    slot_id: ::executils::ExecSlotId,
) {
    for (col, &pid) in sstate.param_ids.iter().enumerate() {
        let mut isnull = false;
        let v = exectuples::slot_getattr(estate.slot_mut(slot_id), col as i32 + 1, &mut isnull);
        let prm = &mut estate.es_param_exec_vals[pid as usize];
        debug_assert!(!prm.exec_plan);
        prm.value = v;
        prm.isnull = isnull;
    }
}

pub(crate) fn store_expr_result<'mcx>(
    sstate: &mut SubPlanExprState<'mcx>,
    estate: &mut EStateData<'mcx>,
    slot_id: ::executils::ExecSlotId,
) -> PgResult<NullableDatum> {
    let slot = estate.slot_mut(slot_id);
    let (attlen, attbyval) = {
        let desc = slot
            .base()
            .tts_tupleDescriptor
            .as_ref()
            .expect("subplan result slot has a descriptor");
        (desc.attrs[0].attlen, desc.attrs[0].attbyval)
    };
    let mut isnull = false;
    let v = exectuples::slot_getattr(slot, 1, &mut isnull);
    if isnull || attbyval {
        return Ok(NullableDatum { value: v, isnull });
    }
    let p = v.as_usize() as *const u8;
    let size = match attlen {
        // SAFETY: non-null by-ref varlena datum; header readable.
        -1 => unsafe { ::types_tuple::varatt::varsize_any(p) },
        -2 => {
            let mut n = 0usize;
            // SAFETY: non-null NUL-terminated cstring datum.
            while unsafe { *p.add(n) } != 0 {
                n += 1;
            }
            n + 1
        }
        l => {
            debug_assert!(l > 0);
            l as usize
        }
    };
    sstate.cur_buf.clear();
    sstate
        .cur_buf
        .try_reserve(size)
        .map_err(|_| estate.es_query_cxt.oom(size))?;
    // SAFETY: `size` bytes readable per the arms above.
    unsafe {
        core::ptr::copy_nonoverlapping(p, sstate.cur_buf.as_mut_ptr(), size);
        sstate.cur_buf.set_len(size);
    }
    Ok(NullableDatum {
        value: Datum::from_usize(sstate.cur_buf.as_ptr() as usize),
        isnull: false,
    })
}
