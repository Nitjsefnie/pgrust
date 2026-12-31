//! Results of groups, and groups over sorted input (nodeAgg.c).

use super::*;

pub(super) fn plain_finish<'mcx>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    process_ordered_aggregates(node, estate)?;
    estate.reset_expr_context(node.ps_ExprContext);
    finalize_aggregates(node, estate, node.pergroup_base)?;
    node.agg_done = true;

    // project_aggregates: the HAVING qual (var-free here) gates the one row.
    if node.proj.has_subplan()
        || !node.proj.param_exec_deps().is_empty()
        || node
            .qual
            .as_deref()
            .is_some_and(|q| q.has_subplan() || !q.param_exec_deps().is_empty())
    {
        let ecxt = node.ps_ExprContext;
        if !::executils::exec_qual_with_subplans(node.qual.as_deref_mut(), estate, ecxt)? {
            estate.instr_count_filtered1(node.instr_idx);
            return Ok(None);
        }
        ::executils::exec_project_with_subplans(
            &mut node.proj,
            estate,
            ecxt,
            node.ps_ResultTupleSlot,
        )?;
        return Ok(Some(node.ps_ResultTupleSlot));
    }
    let mut slots = EvalSlots {
        scan: None,
        inner: None,
        outer: None,
    };
    if !exec_qual(node.qual.as_deref_mut(), &mut slots)? {
        estate.instr_count_filtered1(node.instr_idx);
        return Ok(None);
    }
    let mcx = estate.es_query_cxt;
    let result_slot = estate.slot_mut(node.ps_ResultTupleSlot);
    let mut slots = EvalSlots {
        scan: None,
        inner: None,
        outer: None,
    };
    exec_project(&mut node.proj, &mut slots, result_slot, mcx)?;
    Ok(Some(node.ps_ResultTupleSlot))
}

pub(super) const MAX_FINAL_ARGS: usize = 8;

pub(crate) fn finalize_aggregates<'mcx>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
    pergroup: NonNull<AggPerGroup>,
) -> PgResult<()> {
    let ps_ecxt = node.ps_ExprContext;
    let skip_final = node.skip_final;
    let AggStateData {
        peragg,
        trans_typ,
        agg_node,
        agg_values_base,
        agg_nulls_base,
        persort,
        gsets,
        ..
    } = node;
    for (aggno, pa) in peragg.iter_mut().enumerate() {
        // SAFETY: transno < the once-allocated pergroup array length.
        let pg = unsafe { &*pergroup.as_ptr().add(pa.transno as usize) };
        // C MakeExpandedObjectReadOnly on the transvalue (both arms).
        // SAFETY: a non-null by-ref transvalue points at a live image.
        let trans_value = if !pg.trans_value_is_null && trans_typ[pa.transno as usize].len == -1 {
            unsafe { datum::expandeddatum::make_expanded_object_read_only_internal(pg.trans_value) }
        } else {
            pg.trans_value
        };
        // finalize_partialaggregate (nodeAgg.c): serialfn or raw transvalue.
        if skip_final {
            let per_tuple = estate.ecxt(ps_ecxt).per_tuple_mcx();
            let (value, isnull) = match pa.serialfn.as_mut() {
                None => (trans_value, pg.trans_value_is_null),
                Some(flinfo) => {
                    if flinfo.fn_strict && pg.trans_value_is_null {
                        (Datum::null(), true)
                    } else {
                        let mut fcinfo = LocalFcinfo::<MAX_FINAL_ARGS>::fresh(0);
                        fcinfo.nargs = 1;
                        fcinfo.context = Some(agg_node.cast());
                        // SAFETY: the per-tuple context outlives this stack frame's single call.
                        unsafe { fcinfo.set_result_mcx(per_tuple) };
                        fcinfo.args[0] = NullableDatum {
                            value: trans_value,
                            isnull: pg.trans_value_is_null,
                        };
                        let result = flinfo.invoke(&mut fcinfo)?;
                        let isnull = fcinfo.isnull;
                        // SAFETY: a non-null varlena result points at a live image (C
                        // MakeExpandedObjectReadOnly on the result).
                        let value = if !isnull && pa.resulttype_len == -1 {
                            unsafe {
                                datum::expandeddatum::make_expanded_object_read_only_internal(
                                    result,
                                )
                            }
                        } else {
                            result
                        };
                        (value, isnull)
                    }
                }
            };
            // SAFETY: aggno < the once-allocated result array lengths.
            unsafe {
                agg_values_base.as_ptr().add(aggno).write(value);
                agg_nulls_base.as_ptr().add(aggno).write(isnull);
            }
            continue;
        }
        let mut small = LocalFcinfo::<MAX_FINAL_ARGS>::fresh(pa.agg_collation);
        let fcinfo: &mut FunctionCallInfoBaseData = match pa.wide_fcinfo {
            // SAFETY: query-lifetime arena frame owned by this peragg.
            Some(p) => {
                let wide = unsafe { &mut *p.as_ptr() };
                wide.rearm(pa.agg_collation);
                wide
            }
            None => &mut small,
        };
        let mut anynull = false;
        // The current group's representative tuple: AGG_SORTED holds it in persort.
        let mut outer = match persort.as_mut() {
            Some(ps) => Some(&mut ps.first_slot),
            None => gsets.as_mut().map(|gs| &mut gs.first_slot),
        };
        for (i, es) in pa.direct_args.iter_mut().enumerate() {
            let nd = if trans_needs_driver(es) {
                match outer.as_deref_mut() {
                    Some(o) => {
                        ::executils::exec_eval_expr_with_subplans_outer(es, o, estate, ps_ecxt)?
                    }
                    None => ::executils::exec_eval_expr_with_subplans(es, estate, ps_ecxt)?,
                }
            } else {
                let mut slots = EvalSlots {
                    scan: None,
                    inner: None,
                    outer: outer.as_deref_mut(),
                };
                exec_eval_expr(es, &mut slots)?
            };
            fcinfo.args[i + 1] = nd;
            anynull |= nd.isnull;
        }
        let per_tuple = estate.ecxt(ps_ecxt).per_tuple_mcx();
        let (value, isnull) = match pa.finalfn.as_mut() {
            None => (trans_value, pg.trans_value_is_null),
            Some(flinfo) => {
                let num_final_args = pa.num_final_args as usize;
                fcinfo.nargs = num_final_args as i16;
                fcinfo.context = Some(agg_node.cast());
                // SAFETY: the per-tuple context outlives this stack frame's single call.
                unsafe { fcinfo.set_result_mcx(per_tuple) };
                fcinfo.args[0] = NullableDatum {
                    value: trans_value,
                    isnull: pg.trans_value_is_null,
                };
                anynull |= pg.trans_value_is_null;
                for i in pa.direct_args.len() + 1..num_final_args {
                    fcinfo.args[i] = NullableDatum::null();
                    anynull = true;
                }
                // SAFETY: query-lifetime node; no &mut lives across the call.
                let agg = unsafe { agg_node.as_ref() };
                agg.set_current_agg(NonNull::from(pa.aggref).cast(), pa.trans_shared);
                let out = if flinfo.fn_strict && anynull {
                    (Datum::null(), true)
                } else {
                    let result = flinfo.invoke(fcinfo)?;
                    let isnull = fcinfo.isnull;
                    // C MakeExpandedObjectReadOnly on the result.
                    // SAFETY: a non-null varlena result points at a live image.
                    let value = if !isnull && pa.resulttype_len == -1 {
                        unsafe {
                            datum::expandeddatum::make_expanded_object_read_only_internal(result)
                        }
                    } else {
                        result
                    };
                    (value, isnull)
                };
                agg.clear_current_agg();
                out
            }
        };
        // SAFETY: aggno < the once-allocated result array lengths.
        unsafe {
            agg_values_base.as_ptr().add(aggno).write(value);
            agg_nulls_base.as_ptr().add(aggno).write(isnull);
        }
    }
    Ok(())
}

// agg_retrieve_direct (nodeAgg.c), AGG_SORTED single-set arm: one group per pass.
pub(super) fn agg_retrieve_sorted<'mcx, F>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
    fetch_outer: &mut F,
) -> PgResult<Option<ExecSlotId>>
where
    F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
{
    let mcx = estate.es_query_cxt;
    while !node.agg_done {
        estate.reset_expr_context(node.ps_ExprContext);
        // SAFETY: sole access path to the node during the reset (the frames' copies are raw and
        // dormant between evaluations).
        unsafe { node.agg_node.as_mut() }.reset();

        {
            let AggStateData { persort, .. } = node;
            let ps = persort.as_mut().expect("sorted Agg has persort");
            if ps.have_pending {
                core::mem::swap(&mut ps.first_slot, &mut ps.pending_slot);
                ps.have_pending = false;
            } else {
                match fetch_outer(estate)? {
                    Some(outer_id) => {
                        let outer_slot = estate.slot_mut(outer_id);
                        exectuples::exec_copy_slot(
                            &mut ps.first_slot,
                            outer_slot,
                            ps.slot_mcx,
                            mcx,
                        )?;
                    }
                    None => {
                        node.agg_done = true;
                        return Ok(None);
                    }
                }
            }
        }
        initialize_aggregates(node)?;
        {
            let tmpcontext = node.tmpcontext;
            let AggStateData {
                persort, evaltrans, ..
            } = node;
            let ps = persort.as_mut().expect("sorted Agg has persort");
            let et = evaltrans.as_mut().unwrap();
            if trans_needs_driver(et) {
                ::executils::exec_eval_expr_with_subplans_outer(
                    et,
                    &mut ps.first_slot,
                    estate,
                    tmpcontext,
                )?;
            } else {
                let mut slots = EvalSlots {
                    scan: None,
                    inner: None,
                    outer: Some(&mut ps.first_slot),
                };
                exec_eval_expr(et, &mut slots)?;
            }
        }
        if !node.pertrans_sort.is_empty() {
            collect_ordered_input(node, estate, 1)?;
        }
        estate.reset_expr_context(node.tmpcontext);
        loop {
            let Some(outer_id) = fetch_outer(estate)? else {
                node.agg_done = true;
                break;
            };
            let tmpcontext = node.tmpcontext;
            let AggStateData {
                persort, evaltrans, ..
            } = node;
            let ps = persort.as_mut().expect("sorted Agg has persort");
            let outer_slot = estate.slot_mut(outer_id);
            let mut slots = EvalSlots {
                scan: None,
                inner: Some(&mut ps.first_slot),
                outer: Some(&mut *outer_slot),
            };
            let same_group = match ps.eq.as_mut() {
                Some(eq) => exec_qual(Some(eq), &mut slots)?,
                // numCols == 0: no group boundary, as C's numCols > 0 guard.
                None => true,
            };
            if !same_group {
                exectuples::exec_copy_slot(&mut ps.pending_slot, outer_slot, ps.slot_mcx, mcx)?;
                ps.have_pending = true;
                break;
            }
            let et = evaltrans.as_mut().unwrap();
            if trans_needs_driver(et) {
                estate.ecxt_mut(tmpcontext).ecxt_outertuple = Some(outer_id);
                ::executils::exec_eval_expr_with_subplans(et, estate, tmpcontext)?;
            } else {
                let mut slots = EvalSlots {
                    scan: None,
                    inner: None,
                    outer: Some(&mut *outer_slot),
                };
                exec_eval_expr(et, &mut slots)?;
            }
            if !node.pertrans_sort.is_empty() {
                collect_ordered_input(node, estate, 1)?;
            }
            estate.reset_expr_context(node.tmpcontext);
        }
        process_ordered_aggregates(node, estate)?;
        finalize_aggregates(node, estate, node.pergroup_base)?;

        if node.proj.has_subplan()
            || !node.proj.param_exec_deps().is_empty()
            || node
                .qual
                .as_deref()
                .is_some_and(|q| q.has_subplan() || !q.param_exec_deps().is_empty())
        {
            let ecxt = node.ps_ExprContext;
            let result = node.ps_ResultTupleSlot;
            let instr_idx = node.instr_idx;
            let AggStateData {
                persort,
                qual,
                proj,
                ..
            } = node;
            let ps = persort.as_mut().expect("sorted Agg has persort");
            if !::executils::exec_qual_with_subplans_outer(
                qual.as_deref_mut(),
                &mut ps.first_slot,
                estate,
                ecxt,
            )? {
                estate.instr_count_filtered1(instr_idx);
                continue;
            }
            ::executils::exec_project_with_subplans_outer(
                proj,
                &mut ps.first_slot,
                estate,
                ecxt,
                result,
            )?;
            return Ok(Some(result));
        }
        {
            let AggStateData { persort, qual, .. } = node;
            let ps = persort.as_mut().expect("sorted Agg has persort");
            let mut slots = EvalSlots {
                scan: None,
                inner: None,
                outer: Some(&mut ps.first_slot),
            };
            if !exec_qual(qual.as_deref_mut(), &mut slots)? {
                estate.instr_count_filtered1(node.instr_idx);
                continue;
            }
        }
        let result_slot = estate.slot_mut(node.ps_ResultTupleSlot);
        let ps = node.persort.as_mut().unwrap();
        let mut slots = EvalSlots {
            scan: None,
            inner: None,
            outer: Some(&mut ps.first_slot),
        };
        exec_project(&mut node.proj, &mut slots, result_slot, mcx)?;
        return Ok(Some(node.ps_ResultTupleSlot));
    }
    Ok(None)
}
