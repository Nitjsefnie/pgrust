//! Aggregates with an ORDER BY or DISTINCT of their own (nodeAgg.c).

use super::*;

pub(crate) fn collect_ordered_input<'mcx>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
    nsets: usize,
) -> PgResult<()> {
    let mcx = estate.es_query_cxt;
    let tmp = node.tmpcontext;
    let per_tuple = NonNull::from(estate.ecxt(tmp).per_tuple_mcx().context());
    let AggStateData {
        pertrans_sort,
        trans_typ,
        agg_node,
        pergroup_base,
        ..
    } = node;
    for ps in pertrans_sort.iter_mut() {
        // SAFETY: once-allocated cells the trans program writes (steps.rs).
        if !unsafe { ps.flag.read() } {
            continue;
        }
        // SAFETY: as above.
        unsafe { ps.flag.write(false) };
        if ps.presorted {
            advance_presorted_distinct(
                ps,
                trans_typ[ps.transno],
                *agg_node,
                *pergroup_base,
                // SAFETY: the tmpcontext ExprContext outlives the node (resets recycle the same
                // context object).
                unsafe { per_tuple.as_ref() }.mcx(),
                mcx,
            )?;
            continue;
        }
        for setno in 0..nsets {
            let sort = ps.sortstates[setno]
                .as_mut()
                .expect("ordered pertrans sort begun");
            if ps.datum_sort {
                // SAFETY: scratch slot 0 written by the program this row.
                let nd = unsafe { ps.scratch.read() };
                sort.putdatum(nd.value, nd.isnull)?;
            } else {
                let slot = ps
                    .insert_slot
                    .as_mut()
                    .expect("multi-input ordered agg has a slot");
                exectuples::exec_clear_tuple(slot, mcx);
                {
                    let base = slot.base_mut();
                    for i in 0..ps.num_inputs {
                        // SAFETY: i < num_inputs scratch slots.
                        let nd = unsafe { ps.scratch.as_ptr().add(i).read() };
                        base.tts_values[i] = nd.value;
                        base.tts_isnull[i] = nd.isnull;
                    }
                }
                exectuples::exec_store_virtual_tuple(slot);
                sort.puttupleslot(slot, mcx)?;
            }
        }
    }
    Ok(())
}

pub(super) struct PresortedCtx<'mcx> {
    pub(super) ps: NonNull<PerTransSortData<'mcx>>,
    pub(super) typ: TransTyp,
    pub(super) agg_node: NonNull<AggStateNode>,
    pub(super) pergroup_base: NonNull<AggPerGroup>,
    // tmpcontext's per-tuple context (outlives the node; resets recycle it).
    pub(super) per_tuple: NonNull<MemoryContext>,
    pub(super) mcx: ::mcx::Mcx<'mcx>,
}

pub(super) unsafe fn presorted_hook(ctx: NonNull<()>) -> PgResult<()> {
    // SAFETY: a PresortedCtx installed by exec_init_agg.
    let c = unsafe { ctx.cast::<PresortedCtx<'_>>().as_ref() };
    let ps = unsafe { &mut *c.ps.as_ptr() };
    let per_tuple = unsafe { c.per_tuple.as_ref() }.mcx();
    advance_presorted_distinct(ps, c.typ, c.agg_node, c.pergroup_base, per_tuple, c.mcx)
}

pub(super) fn advance_presorted_distinct<'mcx>(
    ps: &mut PerTransSortData<'mcx>,
    typ: TransTyp,
    agg_node: NonNull<AggStateNode>,
    pergroup_base: NonNull<AggPerGroup>,
    per_tuple: ::mcx::Mcx<'mcx>,
    mcx: ::mcx::Mcx<'mcx>,
) -> PgResult<()> {
    if ps.datum_sort {
        // SAFETY: scratch slot 0 written by the program this row.
        let nd = unsafe { ps.scratch.read() };
        let isdistinct = if !ps.haslast || ps.last_single.isnull != nd.isnull {
            true
        } else if nd.isnull {
            false
        } else {
            let eq = ps.equalfn_one.as_mut().expect("single-col DISTINCT eqfn");
            let mut fc2 = LocalFcinfo::<2>::fresh(ps.agg_collation);
            // SAFETY: the per-tuple context outlives the call (resets recycle the same context
            // object).
            unsafe { fc2.set_result_mcx(per_tuple) };
            fc2.args[0] = NullableDatum {
                value: ps.last_single.value,
                isnull: false,
            };
            fc2.args[1] = NullableDatum {
                value: nd.value,
                isnull: false,
            };
            !eq.invoke(&mut fc2)?.as_bool()
        };
        if !isdistinct {
            return Ok(());
        }
        ps.haslast = true;
        ps.last_single = if !nd.isnull && !ps.input_byval {
            // scratch datums live in per-tuple memory: retain a copy.
            NullableDatum {
                value: copy_scratch_datum(&mut ps.last_buf, nd.value, ps.input_typlen)?,
                isnull: false,
            }
        } else {
            nd
        };
    } else {
        {
            let slot = ps
                .insert_slot
                .as_mut()
                .expect("multi-input ordered agg has a slot");
            exectuples::exec_clear_tuple(slot, mcx);
            {
                let base = slot.base_mut();
                for i in 0..ps.num_inputs {
                    // SAFETY: i < num_inputs scratch slots.
                    let nd = unsafe { ps.scratch.as_ptr().add(i).read() };
                    base.tts_values[i] = nd.value;
                    base.tts_isnull[i] = nd.isnull;
                }
            }
            exectuples::exec_store_virtual_tuple(slot);
        }
        let matched = if ps.haslast {
            let (cur, uniq) = (&mut ps.insert_slot, &mut ps.slot2);
            let mut slots = EvalSlots {
                scan: None,
                inner: uniq.as_mut().map(|s| &mut *s),
                outer: cur.as_mut().map(|s| &mut *s),
            };
            exec_qual(ps.equalfn_multi.as_deref_mut(), &mut slots)?
        } else {
            false
        };
        if matched {
            return Ok(());
        }
        ps.haslast = true;
        let (cur, uniq) = (&mut ps.insert_slot, &mut ps.slot2);
        exectuples::exec_copy_slot(
            uniq.as_mut()
                .expect("presorted multi-col DISTINCT has a uniq slot"),
            cur.as_mut().expect("multi-input ordered agg has a slot"),
            mcx,
            mcx,
        )?;
    }

    // SAFETY: transno < numtrans of the once-allocated pergroup array.
    let pg = unsafe { pergroup_base.as_ptr().add(ps.transno) };
    let mut small = LocalFcinfo::<MAX_ORDERED_TRANS_ARGS>::fresh(ps.agg_collation);
    let fcinfo = ps.arm_transfn_fcinfo(&mut small);
    fcinfo.context = Some(agg_node.cast());
    // SAFETY: as the equalfn arming above.
    unsafe { fcinfo.set_result_mcx(per_tuple) };
    for i in 0..ps.num_trans_inputs {
        // SAFETY: i < num_inputs scratch slots (num_trans_inputs <= num_inputs).
        fcinfo.args[i + 1] = unsafe { ps.scratch.as_ptr().add(i).read() };
    }
    advance_transition_function(
        &mut *fcinfo,
        &mut ps.transfn,
        typ,
        ps.num_trans_inputs,
        agg_node,
        pg,
    )
}

pub(super) fn advance_transition_function(
    fcinfo: &mut FunctionCallInfoBaseData,
    transfn: &mut FmgrInfo,
    typ: TransTyp,
    num_trans_inputs: usize,
    agg_node: NonNull<AggStateNode>,
    pg: *mut AggPerGroup,
) -> PgResult<()> {
    // SAFETY: pg is the once-allocated pergroup slot, sole live pointer here.
    unsafe {
        if transfn.fn_strict {
            for i in 1..=num_trans_inputs {
                if fcinfo.args[i].isnull {
                    return Ok(());
                }
            }
            if (*pg).no_trans_value {
                let v = fcinfo.args[1];
                let value = if !typ.byval {
                    ::execexpr::agg_datum_copy(agg_node.as_ref().aggcontext(), v.value, typ.len)?
                } else {
                    v.value
                };
                (*pg) = AggPerGroup {
                    trans_value: value,
                    trans_value_is_null: false,
                    no_trans_value: false,
                };
                return Ok(());
            }
            if (*pg).trans_value_is_null {
                return Ok(());
            }
        }
        fcinfo.args[0] = NullableDatum {
            value: (*pg).trans_value,
            isnull: (*pg).trans_value_is_null,
        };
        fcinfo.isnull = false;
        let result = transfn.invoke(fcinfo)?;
        let isnull = fcinfo.isnull;
        let old = (*pg).trans_value;
        let new_val = if !typ.byval && result.as_usize() != old.as_usize() {
            let aggcontext = agg_node.as_ref().aggcontext();
            let copied = if !isnull {
                ::execexpr::agg_datum_copy(aggcontext, result, typ.len)?
            } else {
                Datum::null()
            };
            if !(*pg).trans_value_is_null {
                ::execexpr::agg_datum_free(aggcontext, old, typ.len);
            }
            copied
        } else {
            result
        };
        (*pg).trans_value = new_val;
        (*pg).trans_value_is_null = isnull;
    }
    Ok(())
}

pub(super) fn process_ordered_aggregates<'mcx>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    let base = node.pergroup_base;
    process_ordered_aggregates_set(node, estate, 0, base)
}

pub(crate) fn process_ordered_aggregates_set<'mcx>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
    setno: usize,
    set_pergroup_base: NonNull<AggPerGroup>,
) -> PgResult<()> {
    if node.pertrans_sort.is_empty() {
        return Ok(());
    }
    let mcx = estate.es_query_cxt;
    let tmp = node.tmpcontext;
    let AggStateData {
        pertrans_sort,
        trans_typ,
        agg_node,
        ..
    } = node;
    let pergroup_base = &set_pergroup_base;
    for ps in pertrans_sort.iter_mut() {
        if ps.presorted {
            if ps.haslast {
                ps.haslast = false;
                ps.last_single = NullableDatum::null();
                if let Some(s2) = ps.slot2.as_mut() {
                    exectuples::exec_clear_tuple(s2, mcx);
                }
            }
            continue;
        }
        // SAFETY: transno < numtrans of the once-allocated pergroup array.
        let pg = unsafe { pergroup_base.as_ptr().add(ps.transno) };
        let typ = trans_typ[ps.transno];
        let mut small = LocalFcinfo::<MAX_ORDERED_TRANS_ARGS>::fresh(ps.agg_collation);
        let fcinfo = ps.arm_transfn_fcinfo(&mut small);
        fcinfo.context = Some(agg_node.cast());
        // SAFETY: the per-tuple context outlives every call below (resets recycle the same context
        // object).
        unsafe { fcinfo.set_result_mcx(estate.ecxt(tmp).per_tuple_mcx()) };
        let mut sort = ps.sortstates[setno]
            .take()
            .expect("ordered pertrans sort begun");
        sort.performsort()?;
        let spilled = sort.spilled();
        if ps.datum_sort {
            let byref_typlen = if spilled {
                sort.datum_byref_typlen()
            } else {
                0
            };
            let mut old_buf: PgVec<'mcx, u8> = PgVec::new_in(mcx);
            let mut old: Option<NullableDatum> = None;
            while let Some(nd) = sort.getdatum(true)? {
                estate.reset_expr_context(tmp);
                if ps.num_distinct_cols > 0 {
                    if let Some(o) = old {
                        let equal = if o.isnull && nd.isnull {
                            true
                        } else if o.isnull != nd.isnull {
                            false
                        } else {
                            let eq = ps.equalfn_one.as_mut().expect("single-col DISTINCT eqfn");
                            let mut fc2 = LocalFcinfo::<2>::fresh(ps.agg_collation);
                            // SAFETY: as the transfn arming above.
                            unsafe { fc2.set_result_mcx(estate.ecxt(tmp).per_tuple_mcx()) };
                            fc2.args[0] = NullableDatum {
                                value: o.value,
                                isnull: false,
                            };
                            fc2.args[1] = NullableDatum {
                                value: nd.value,
                                isnull: false,
                            };
                            eq.invoke(&mut fc2)?.as_bool()
                        };
                        if equal {
                            continue;
                        }
                    }
                }
                fcinfo.args[1] = nd;
                advance_transition_function(
                    &mut *fcinfo,
                    &mut ps.transfn,
                    typ,
                    ps.num_trans_inputs,
                    *agg_node,
                    pg,
                )?;
                old = Some(if byref_typlen != 0 && !nd.isnull {
                    NullableDatum {
                        value: copy_scratch_datum(&mut old_buf, nd.value, byref_typlen)?,
                        isnull: false,
                    }
                } else {
                    nd
                });
            }
            sort.end();
        } else {
            let mut have_old = false;
            loop {
                let got =
                    sort.gettupleslot(true, spilled, ps.slot1.as_mut().expect("sortslot"), mcx)?;
                if !got {
                    break;
                }
                // process_ordered_aggregate_multi (nodeAgg.c:973).
                check_for_interrupts()?;
                let matched = if ps.num_distinct_cols > 0 && have_old {
                    let (s1, s2) = (
                        // Two disjoint options; split borrows via as_mut.
                        &mut ps.slot1,
                        &mut ps.slot2,
                    );
                    let mut slots = EvalSlots {
                        scan: None,
                        inner: s2.as_mut().map(|s| &mut *s),
                        outer: s1.as_mut().map(|s| &mut *s),
                    };
                    exec_qual(ps.equalfn_multi.as_deref_mut(), &mut slots)?
                } else {
                    false
                };
                if !matched {
                    {
                        let s1 = ps.slot1.as_mut().unwrap();
                        exectuples::slot_getsomeattrs(s1, ps.num_trans_inputs as i32);
                        let base = s1.base();
                        for i in 0..ps.num_trans_inputs {
                            fcinfo.args[i + 1] = NullableDatum {
                                value: base.tts_values[i],
                                isnull: base.tts_isnull[i],
                            };
                        }
                    }
                    advance_transition_function(
                        &mut *fcinfo,
                        &mut ps.transfn,
                        typ,
                        ps.num_trans_inputs,
                        *agg_node,
                        pg,
                    )?;
                    if ps.num_distinct_cols > 0 {
                        core::mem::swap(&mut ps.slot1, &mut ps.slot2);
                        have_old = true;
                    }
                }
                estate.reset_expr_context(tmp);
                exectuples::exec_clear_tuple(ps.slot1.as_mut().unwrap(), mcx);
            }
            exectuples::exec_clear_tuple(ps.slot1.as_mut().unwrap(), mcx);
            if let Some(s2) = ps.slot2.as_mut() {
                exectuples::exec_clear_tuple(s2, mcx);
            }
            sort.end();
        }
    }
    Ok(())
}

/// The held-comparand copy for spilled by-ref datum sorts (C datumCopy + pfree per replaced value.
pub(super) fn copy_scratch_datum<'m>(
    buf: &mut PgVec<'m, u8>,
    val: Datum,
    typlen: i16,
) -> PgResult<Datum> {
    let src = val.as_usize() as *const u8;
    // SAFETY: non-null by-ref datum readable for its full size.
    let size = unsafe {
        if typlen == -1 {
            ::types_tuple::varatt::varsize_any(src)
        } else {
            typlen as usize
        }
    };
    buf.clear();
    ::mcx::pgvec_reserve(buf, size)?;
    // SAFETY: reserved size bytes; src readable per above; regions disjoint.
    unsafe {
        core::ptr::copy_nonoverlapping(src, buf.as_mut_ptr(), size);
        buf.set_len(size);
    }
    Ok(Datum::from_usize(buf.as_ptr() as usize))
}

#[inline]
pub(crate) fn trans_needs_driver(et: &ExprState<'_>) -> bool {
    et.has_subplan() || !et.param_exec_deps().is_empty()
}
