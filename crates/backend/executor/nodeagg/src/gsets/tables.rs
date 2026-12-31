//! Rows of grouping sets in their hash tables (nodeAgg.c).

use super::*;

pub(crate) fn initialize_hash_entry_gs<'mcx>(
    h: &mut HashSetsState<'mcx>,
    setno: usize,
    ix: u32,
    trans_init: &[::datum::NullableDatum],
    trans_typ: &[crate::TransTyp],
    table_mcx: Mcx<'mcx>,
    mcx: Mcx<'mcx>,
) -> PgResult<()> {
    h.hash_ngroups_current += 1;
    hash_agg_check_limits_gs(h, table_mcx, mcx)?;
    if trans_init.is_empty() {
        return Ok(());
    }
    let ph = &mut h.perhash[setno];
    let pergroup = ph
        .hashtable
        .entry_additional(ix)
        .expect("numtrans > 0 tables carry additional space")
        .cast::<AggPerGroup>();
    for (transno, init) in trans_init.iter().enumerate() {
        let typ = trans_typ[transno];
        let value = if !init.isnull && !typ.byval {
            // SAFETY: node-lifetime initval datum copied into the table context (C's hashcontext
            // datumCopy).
            unsafe { ::execexpr::agg_datum_copy(table_mcx, init.value, typ.len)? }
        } else {
            init.value
        };
        // SAFETY: the entry's additional block holds numtrans AggPerGroup slots (execgrouping
        // contract).
        unsafe {
            pergroup.as_ptr().add(transno).write(AggPerGroup {
                trans_value: value,
                trans_value_is_null: init.isnull,
                no_trans_value: init.isnull,
            });
        }
    }
    // SAFETY: once-allocated cell the trans steps read.
    unsafe { ph.cell.write(pergroup) };
    Ok(())
}

// lookup_hash_entries (nodeAgg.c): one create-or-find per hash set.
pub(crate) fn prepare_hash_set_entry<'mcx>(
    hash: &mut HashSetsState<'mcx>,
    setno: usize,
    trans_init: &[::datum::NullableDatum],
    trans_typ: &[crate::TransTyp],
    table_mcx: Mcx<'mcx>,
    input_slot: &mut SlotData<'mcx>,
    mcx: Mcx<'mcx>,
) -> PgResult<bool> {
    let ph = &mut hash.perhash[setno];
    exectuples::slot_getsomeattrs(input_slot, ph.largest_grp_col_idx);
    exectuples::exec_clear_tuple(&mut ph.hashslot, mcx);
    {
        let src = input_slot.base();
        let dst = ph.hashslot.base_mut();
        for (i, &attno) in ph.hash_grp_col_idx_input.iter().enumerate() {
            let v = (attno - 1) as usize;
            dst.tts_values[i] = src.tts_values[v];
            dst.tts_isnull[i] = src.tts_isnull[v];
        }
    }
    exectuples::exec_store_virtual_tuple(&mut ph.hashslot);

    let hashval = ph.hashtable.hash_slot(&mut ph.hashslot)?;
    let use_table = !hash.spill_mode;
    let ph = &mut hash.perhash[setno];
    let (ix, isnew) = ph.hashtable.lookup(
        &mut ph.hashslot,
        hashval,
        use_table.then_some(table_mcx),
        mcx,
    )?;
    let Some(ix) = ix else {
        // SAFETY: once-allocated cell; the null-checked trans steps skip it.
        unsafe { ph.cell.write(agg_pergroup_null()) };
        spill_tuple_gs(hash, setno, 0, Some(input_slot), hashval, mcx)?;
        return Ok(false);
    };
    if isnew {
        initialize_hash_entry_gs(hash, setno, ix, trans_init, trans_typ, table_mcx, mcx)?;
    } else if !trans_init.is_empty() {
        let ph = &mut hash.perhash[setno];
        let pergroup = ph
            .hashtable
            .entry_additional(ix)
            .expect("numtrans > 0 tables carry additional space")
            .cast::<AggPerGroup>();
        // SAFETY: once-allocated cell the trans steps read.
        unsafe { ph.cell.write(pergroup) };
    }
    Ok(true)
}

pub(crate) fn lookup_hash_entries_slot<'mcx>(
    hash: &mut HashSetsState<'mcx>,
    trans_init: &[::datum::NullableDatum],
    trans_typ: &[crate::TransTyp],
    agg_node: NonNull<::types_fmgr::AggStateNode>,
    input_slot: &mut SlotData<'mcx>,
    mcx: Mcx<'mcx>,
) -> PgResult<()> {
    // SAFETY: read of the once-allocated node; no &mut is live to it.
    let table_mcx = unsafe { agg_node.as_ref() }.aggcontext();
    let numsets = hash.perhash.len();
    for setno in 0..numsets {
        prepare_hash_set_entry(
            hash, setno, trans_init, trans_typ, table_mcx, input_slot, mcx,
        )?;
    }
    Ok(())
}

pub(crate) fn lookup_hash_entries_id<'mcx>(
    hash: &mut HashSetsState<'mcx>,
    trans_init: &[::datum::NullableDatum],
    trans_typ: &[crate::TransTyp],
    agg_node: NonNull<::types_fmgr::AggStateNode>,
    outer_id: ExecSlotId,
    estate: &mut EStateData<'mcx>,
    mcx: Mcx<'mcx>,
) -> PgResult<()> {
    let input_slot = estate.slot_mut(outer_id);
    lookup_hash_entries_slot(hash, trans_init, trans_typ, agg_node, input_slot, mcx)
}

// agg_fill_hash_table (nodeAgg.c), grouping-sets AGG_HASHED form.
pub(crate) fn agg_fill_hash_table<'mcx, F>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
    fetch_outer: &mut F,
) -> PgResult<()>
where
    F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
{
    let mcx = estate.es_query_cxt;
    while let Some(outer_id) = fetch_outer(estate)? {
        let tmpcontext = node.tmpcontext;
        estate.ecxt_mut(tmpcontext).ecxt_outertuple = Some(outer_id);
        {
            let AggStateData {
                gsets,
                trans_init,
                trans_typ,
                agg_node,
                ..
            } = node;
            let gs = gsets.as_mut().unwrap();
            let h = gs.hash.as_mut().expect("hashed grouping sets");
            lookup_hash_entries_id(h, trans_init, trans_typ, *agg_node, outer_id, estate, mcx)?;
            let et = h
                .hash_trans
                .as_mut()
                .expect("AGG_HASHED grouping sets carry hash_trans");
            if crate::trans_needs_driver(et) {
                ::executils::exec_eval_expr_with_subplans(et, estate, tmpcontext)?;
            } else {
                let outer_slot = estate.slot_mut(outer_id);
                let mut slots = EvalSlots {
                    scan: None,
                    inner: None,
                    outer: Some(outer_slot),
                };
                exec_eval_expr(et, &mut slots)?;
            }
        }
        estate.reset_expr_context(node.tmpcontext);
    }
    hashagg_finish_initial_spills_gs(node, estate)?;
    let gs = node.gsets.as_mut().unwrap();
    let h = gs.hash.as_mut().unwrap();
    h.table_filled = true;
    h.current_set = 0;
    for ph in h.perhash.iter_mut() {
        ph.hashiter = 0;
    }
    Ok(())
}

pub(crate) fn update_hash_metrics(
    node: &mut AggStateData<'_>,
    estate: &mut EStateData<'_>,
    from_tape: bool,
    npartitions: usize,
) {
    let gs = node.gsets.as_mut().unwrap();
    let h = gs.hash.as_mut().unwrap();
    // SAFETY: read of the once-allocated node; no &mut is live to it.
    let aggctx = unsafe { node.agg_node.as_ref() }.aggcontext();
    let meta: usize = h.perhash.iter().map(|ph| ph.hashtable.meta_mem()).sum();
    let hashkey_mem = aggctx.context().subtree_allocated();
    let buffer_mem = npartitions * crate::HASHAGG_WRITE_BUFFER_SIZE as usize
        + if from_tape {
            crate::HASHAGG_READ_BUFFER_SIZE as usize
        } else {
            0
        };
    let total = (meta + hashkey_mem + buffer_mem) as u64;
    let id = node.plan.plan.plan_node_id;
    let ai = crate::agg_instrumentation(estate, id);
    ai.hash_mem_peak = ai.hash_mem_peak.max(total);
    if let Some(ts) = node
        .gsets
        .as_ref()
        .unwrap()
        .hash
        .as_ref()
        .unwrap()
        .tapeset
        .as_ref()
    {
        let disk_used = ts.blocks() as u64 * 8;
        ai.hash_disk_used = ai.hash_disk_used.max(disk_used);
    }
    let h = node.gsets.as_mut().unwrap().hash.as_mut().unwrap();
    if h.hash_ngroups_current > 0 {
        h.hashentrysize = 16.0 + hashkey_mem as f64 / h.hash_ngroups_current as f64;
    }
}

// agg_retrieve_hash_table(_in_memory) (nodeAgg.c), multi-set form: walk each set's table in turn.
pub(crate) fn agg_retrieve_hash_table<'mcx>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    let mcx = estate.es_query_cxt;
    loop {
        // agg_retrieve_hash_table_in_memory (nodeAgg.c:2895): per entry.
        crate::check_for_interrupts()?;
        estate.reset_expr_context(node.ps_ExprContext);
        // After exhausting the in-memory tables, try refilling from a spilled batch
        // (agg_retrieve_hash_table's outer retry in C).
        let (current_set, ix) = 'find: loop {
            {
                let gs = &mut **node.gsets.as_mut().unwrap();
                let h = gs.hash.as_mut().expect("hashed grouping sets");
                let HashSetsState {
                    perhash,
                    current_set,
                    ..
                } = h;
                loop {
                    let ph = &mut perhash[*current_set];
                    if let Some(ix) = ph.hashtable.iterate(&mut ph.hashiter) {
                        break 'find (*current_set, ix);
                    }
                    if *current_set + 1 < perhash.len() {
                        *current_set += 1;
                        perhash[*current_set].hashiter = 0;
                    } else {
                        break;
                    }
                }
            }
            if !agg_refill_hash_table_gs(node, estate)? {
                node.agg_done = true;
                return Ok(None);
            }
        };
        let pergroup = {
            let AggStateData { gsets, .. } = node;
            let gs = &mut **gsets.as_mut().unwrap();
            let GroupingSetsState {
                hash,
                grouped_cols_cell,
                ..
            } = gs;
            let h = hash.as_mut().expect("hashed grouping sets");
            let HashSetsState {
                perhash,
                hash_first_slot,
                ..
            } = h;
            let ph = &mut perhash[current_set];
            let tup = ph.hashtable.entry_tuple(ix);
            // SAFETY: entry images live in the node's table context for the table's lifetime.
            unsafe { exectuples::exec_store_minimal_tuple_ptr(&mut ph.retrieve_slot, mcx, tup) };
            exectuples::slot_getallattrs(&mut ph.retrieve_slot);

            exectuples::exec_store_all_null_tuple(hash_first_slot, mcx);
            {
                let src = ph.retrieve_slot.base();
                let dst = hash_first_slot.base_mut();
                for (i, &attno) in ph.hash_grp_col_idx_input.iter().enumerate() {
                    let v = (attno - 1) as usize;
                    dst.tts_values[v] = src.tts_values[i];
                    dst.tts_isnull[v] = src.tts_isnull[i];
                }
            }
            // Publish the set's grouped_cols for EEOP_GROUPING_FUNC; the
            // projection nulling is vacuous here (unstored cols are NULL).
            // SAFETY: once-allocated cell; grouped_cols is stable after init.
            unsafe {
                grouped_cols_cell.write(GroupedColsCell {
                    ptr: ph.grouped_cols.as_ptr(),
                    len: ph.grouped_cols.len(),
                })
            };
            ph.hashtable
                .entry_additional(ix)
                .map_or(NonNull::dangling(), |p| p.cast())
        };
        crate::finalize_aggregates(node, estate, pergroup)?;

        // Qual/tlist SubPlans need the suspension drivers (node-ecxt), same
        // as the plain and sorted retrieval paths.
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
                gsets, qual, proj, ..
            } = node;
            let h = gsets.as_mut().unwrap().hash.as_mut().unwrap();
            if !::executils::exec_qual_with_subplans_outer(
                qual.as_deref_mut(),
                &mut h.hash_first_slot,
                estate,
                ecxt,
            )? {
                estate.instr_count_filtered1(instr_idx);
                continue;
            }
            ::executils::exec_project_with_subplans_outer(
                proj,
                &mut h.hash_first_slot,
                estate,
                ecxt,
                result,
            )?;
            return Ok(Some(result));
        }
        {
            let AggStateData { gsets, qual, .. } = node;
            let h = gsets.as_mut().unwrap().hash.as_mut().unwrap();
            let mut slots = EvalSlots {
                scan: None,
                inner: None,
                outer: Some(&mut h.hash_first_slot),
            };
            if !exec_qual(qual.as_deref_mut(), &mut slots)? {
                estate.instr_count_filtered1(node.instr_idx);
                continue;
            }
        }
        let result_slot = estate.slot_mut(node.ps_ResultTupleSlot);
        let h = node.gsets.as_mut().unwrap().hash.as_mut().unwrap();
        let mut slots = EvalSlots {
            scan: None,
            inner: None,
            outer: Some(&mut h.hash_first_slot),
        };
        exec_project(&mut node.proj, &mut slots, result_slot, mcx)?;
        return Ok(Some(node.ps_ResultTupleSlot));
    }
}
