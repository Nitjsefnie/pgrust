//! Groups in a hash table (nodeAgg.c, agg_fill_hash_table, agg_retrieve_hash_table).

use super::*;

// agg_fill_hash_table (nodeAgg.c): drain the child through the hash lookup + transition program.
pub(super) fn agg_fill_hash_table<'mcx, F>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
    fetch_outer: &mut F,
) -> PgResult<()>
where
    F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
{
    while let Some(outer_id) = fetch_outer(estate)? {
        estate.ecxt_mut(node.tmpcontext).ecxt_outertuple = Some(outer_id);
        let et = if lookup_hash_entry(node, estate, outer_id)? {
            node.evaltrans.as_mut().unwrap()
        } else {
            node.evaltrans_spill.as_mut().unwrap()
        };
        if trans_needs_driver(et) {
            ::executils::exec_eval_expr_with_subplans(et, estate, node.tmpcontext)?;
        } else {
            let outer_slot = estate.slot_mut(outer_id);
            let mut slots = EvalSlots {
                scan: None,
                inner: None,
                outer: Some(outer_slot),
            };
            exec_eval_expr(et, &mut slots)?;
        }
        estate.reset_expr_context(node.tmpcontext);
    }
    hashagg_finish_initial_spills(node, estate)?;
    let ph = node.perhash.as_mut().unwrap();
    ph.table_filled = true;
    ph.hashiter = 0;
    Ok(())
}

// hash_agg_update_metrics (nodeAgg.c).
pub(super) fn hash_agg_update_metrics(
    node: &mut AggStateData<'_>,
    estate: &mut EStateData<'_>,
    from_tape: bool,
    npartitions: usize,
) {
    let ph = node.perhash.as_mut().expect("hashed Agg has perhash");
    // SAFETY: read of the once-allocated node; no &mut is live to it.
    let aggctx = unsafe { node.agg_node.as_ref() }.aggcontext();
    let meta_mem = ph.hashtable.meta_mem() as u64;
    let entry_mem = ph.table_ctx.subtree_allocated() as u64;
    let hashkey_mem = aggctx.context().subtree_allocated() as u64;
    let buffer_mem = npartitions as u64 * HASHAGG_WRITE_BUFFER_SIZE as u64
        + if from_tape {
            HASHAGG_READ_BUFFER_SIZE as u64
        } else {
            0
        };
    let total = meta_mem + entry_mem + hashkey_mem + buffer_mem;
    let id = node.plan.plan.plan_node_id;
    let ai = agg_instrumentation(estate, id);
    ai.hash_mem_peak = ai.hash_mem_peak.max(total);
    if let Some(ts) = ph.spill.tapeset.as_ref() {
        // BLCKSZ / 1024.
        let disk_used = ts.blocks() as u64 * 8;
        ai.hash_disk_used = ai.hash_disk_used.max(disk_used);
    }
    if ph.hash_ngroups_current > 0 {
        // 16 = C TupleHashEntrySize().
        ph.spill.hashentrysize = 16.0 + hashkey_mem as f64 / ph.hash_ngroups_current as f64;
    }
}

// prepare_hash_slot (nodeAgg.c).
#[inline(always)]
pub(super) fn prepare_hash_slot<'mcx>(
    hashslot: &mut SlotData<'mcx>,
    hash_grp_col_idx_input: &[i16],
    largest_grp_col_idx: i32,
    input: &mut SlotData<'mcx>,
    mcx: ::mcx::Mcx<'mcx>,
) {
    exectuples::slot_getsomeattrs(input, largest_grp_col_idx);
    exectuples::exec_clear_tuple(hashslot, mcx);
    {
        let src = input.base();
        let dst = hashslot.base_mut();
        for (i, &attno) in hash_grp_col_idx_input.iter().enumerate() {
            let v = (attno - 1) as usize;
            dst.tts_values[i] = src.tts_values[v];
            dst.tts_isnull[i] = src.tts_isnull[v];
        }
    }
    exectuples::exec_store_virtual_tuple(hashslot);
}

// prepare_hash_slot + lookup_hash_entries (nodeAgg.c), single set: false =
// spill-mode miss, tuple spilled, the caller skips the transition program.
pub(super) fn lookup_hash_entry<'mcx>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
    outer_id: ExecSlotId,
) -> PgResult<bool> {
    let mcx = estate.es_query_cxt;
    let AggStateData {
        perhash,
        trans_init,
        trans_typ,
        agg_node,
        ..
    } = node;
    let ph = perhash.as_mut().expect("hashed Agg has perhash");

    let outer_slot = estate.slot_mut(outer_id);
    {
        let PerHashData {
            hashslot,
            hash_grp_col_idx_input,
            largest_grp_col_idx,
            ..
        } = &mut *ph;
        prepare_hash_slot(
            hashslot,
            hash_grp_col_idx_input,
            *largest_grp_col_idx,
            outer_slot,
            mcx,
        );
    }

    let hash = ph.hashtable.hash_slot(&mut ph.hashslot)?;
    let table_mcx = ph.table_ctx.mcx();
    let use_table = !ph.spill.mode;
    let (ix, isnew) =
        ph.hashtable
            .lookup(&mut ph.hashslot, hash, use_table.then_some(table_mcx), mcx)?;
    let Some(ix) = ix else {
        // SAFETY: once-allocated cell; only the null-checked spill program reads it.
        unsafe { ph.pergroup_cell.write(agg_pergroup_null()) };
        hashagg_spill_tuple(&mut ph.spill, Some(outer_slot), hash, mcx)?;
        return Ok(false);
    };
    if isnew {
        initialize_hash_entry(ph, trans_init, trans_typ, *agg_node, ix, mcx)?;
    } else if !trans_init.is_empty() {
        let pergroup = ph
            .hashtable
            .entry_additional(ix)
            .expect("numtrans > 0 tables carry additional space")
            .cast::<AggPerGroup>();
        // SAFETY: the cell is a once-allocated live slot the trans steps read.
        unsafe { ph.pergroup_cell.write(pergroup) };
    }
    Ok(true)
}

// agg_retrieve_hash_table(_in_memory) (nodeAgg.c): one qual-passing group per
// call, the representative tuple rebuilt into the outer-format first_slot.
pub(super) fn agg_retrieve_hash_table<'mcx>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    let mcx = estate.es_query_cxt;
    loop {
        // agg_retrieve_hash_table_in_memory (nodeAgg.c:2895): per entry.
        check_for_interrupts()?;
        estate.reset_expr_context(node.ps_ExprContext);

        let pergroup = {
            let next = {
                let ph = node.perhash.as_mut().expect("hashed Agg has perhash");
                ph.hashtable.iterate(&mut ph.hashiter)
            };
            let Some(ix) = next else {
                if !agg_refill_hash_table(node, estate)? {
                    node.agg_done = true;
                    return Ok(None);
                }
                continue;
            };
            {
                let ph = node.perhash.as_mut().expect("hashed Agg has perhash");

                let tup = ph.hashtable.entry_tuple(ix);
                // SAFETY: entry images live in the node's table context for the
                // table's lifetime.
                unsafe {
                    exectuples::exec_store_minimal_tuple_ptr(&mut ph.retrieve_slot, mcx, tup)
                };
                exectuples::slot_getallattrs(&mut ph.retrieve_slot);

                exectuples::exec_store_all_null_tuple(&mut ph.first_slot, mcx);
                {
                    let PerHashData {
                        retrieve_slot: hashslot,
                        first_slot,
                        hash_grp_col_idx_input,
                        ..
                    } = &mut *ph;
                    let src = hashslot.base();
                    let dst = first_slot.base_mut();
                    for (i, &attno) in hash_grp_col_idx_input.iter().enumerate() {
                        let v = (attno - 1) as usize;
                        dst.tts_values[v] = src.tts_values[i];
                        dst.tts_isnull[v] = src.tts_isnull[i];
                    }
                }
                ph.hashtable
                    .entry_additional(ix)
                    .map_or(NonNull::dangling(), |p| p.cast())
            }
        };
        // Written by lookup_hash_entry.
        finalize_aggregates(node, estate, pergroup)?;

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
                perhash,
                qual,
                proj,
                ..
            } = node;
            let ph = perhash.as_mut().unwrap();
            if !::executils::exec_qual_with_subplans_outer(
                qual.as_deref_mut(),
                &mut ph.first_slot,
                estate,
                ecxt,
            )? {
                estate.instr_count_filtered1(instr_idx);
                continue;
            }
            ::executils::exec_project_with_subplans_outer(
                proj,
                &mut ph.first_slot,
                estate,
                ecxt,
                result,
            )?;
            return Ok(Some(result));
        }
        {
            let AggStateData { perhash, qual, .. } = node;
            let ph = perhash.as_mut().unwrap();
            let mut slots = EvalSlots {
                scan: None,
                inner: None,
                outer: Some(&mut ph.first_slot),
            };
            if !exec_qual(qual.as_deref_mut(), &mut slots)? {
                estate.instr_count_filtered1(node.instr_idx);
                continue;
            }
        }
        let result_slot = estate.slot_mut(node.ps_ResultTupleSlot);
        let ph = node.perhash.as_mut().unwrap();
        let mut slots = EvalSlots {
            scan: None,
            inner: None,
            outer: Some(&mut ph.first_slot),
        };
        exec_project(&mut node.proj, &mut slots, result_slot, mcx)?;
        return Ok(Some(node.ps_ResultTupleSlot));
    }
}
