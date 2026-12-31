//! Grouping sets past their memory: tuples written out and read back (nodeAgg.c).

use super::*;

pub(crate) fn hash_agg_check_limits_gs<'mcx>(
    h: &mut HashSetsState<'mcx>,
    aggctx: Mcx<'_>,
    mcx: Mcx<'mcx>,
) -> PgResult<()> {
    let ngroups = h.hash_ngroups_current;
    let meta_mem: usize = h.perhash.iter().map(|ph| ph.hashtable.meta_mem()).sum();
    let total_mem = meta_mem + aggctx.context().subtree_allocated();
    if ngroups > 0 && (total_mem > h.hash_mem_limit || ngroups > h.hash_ngroups_limit) {
        h.spill_mode = true;
        if !h.ever_spilled {
            h.ever_spilled = true;
            h.tapeset = Some(LogicalTapeSet::create(mcx, true)?);
        }
        ::mcx::release_retained();
    }
    Ok(())
}

// hashagg_spill_tuple (nodeAgg.c), grouping-sets form: `input` None reads from `h.rslot` (the
// refill batch's just-read tuple).
pub(crate) fn spill_tuple_gs<'mcx>(
    h: &mut HashSetsState<'mcx>,
    setno: usize,
    used_bits: u32,
    input: Option<&mut SlotData<'mcx>>,
    hash: u32,
    mcx: Mcx<'mcx>,
) -> PgResult<()> {
    let HashSetsState {
        perhash,
        tapeset,
        wslot,
        rslot,
        all_cols_needed,
        max_colno_needed,
        colnos_needed,
        tmp_ctx,
        hashentrysize,
        ..
    } = h;
    let tapeset = tapeset.as_mut().expect("spill mode has a tapeset");
    let ph = &mut perhash[setno];
    if ph.spill.is_none() {
        ph.spill = Some(crate::hashagg_spill_init(
            mcx,
            tapeset,
            used_bits,
            ph.num_groups,
            *hashentrysize,
        )?);
    }
    let spill = ph.spill.as_mut().unwrap();
    let input = match input {
        Some(s) => s,
        None => rslot,
    };
    let slot = if !*all_cols_needed {
        exectuples::slot_getsomeattrs(input, *max_colno_needed);
        exectuples::exec_clear_tuple(wslot, mcx);
        {
            let src = input.base();
            let dst = wslot.base_mut();
            for (i, &needed) in colnos_needed.iter().enumerate() {
                if needed {
                    dst.tts_values[i] = src.tts_values[i];
                    dst.tts_isnull[i] = src.tts_isnull[i];
                } else {
                    dst.tts_isnull[i] = true;
                }
            }
        }
        exectuples::exec_store_virtual_tuple(wslot);
        wslot
    } else {
        input
    };
    {
        let fetched = exectuples::exec_fetch_slot_minimal_tuple(slot, mcx, tmp_ctx.mcx())?;
        let (ptr, len): (*const u8, usize) = match &fetched {
            // SAFETY: live image led by t_len.
            exectuples::FetchedMinimalTuple::Slot(p, _) => {
                (p.as_ptr().cast(), unsafe { (*p.as_ptr()).t_len } as usize)
            }
            exectuples::FetchedMinimalTuple::Copied(t) => (t.as_ptr(), t.t_len() as usize),
        };
        let partition = if spill.shift < 32 {
            ((hash & spill.mask) >> spill.shift) as usize
        } else {
            0
        };
        spill.ntuples[partition] += 1;
        // Hash the hash: partition-shared bits skew the HLL otherwise.
        spill.hll_card[partition].add(::hashfn::hash_bytes_uint32(hash));
        let tape = spill.partitions[partition];
        tapeset.write(tape, &hash.to_ne_bytes())?;
        // SAFETY: len readable bytes per the fetch above.
        tapeset.write(tape, unsafe { core::slice::from_raw_parts(ptr, len) })?;
    }
    tmp_ctx.reset();
    Ok(())
}

// hashagg_spill_finish (nodeAgg.c): one HashAggBatchGs per non-empty
// partition, tagged with the set it belongs to.
pub(crate) fn spill_finish_gs<'mcx>(
    h: &mut HashSetsState<'mcx>,
    setno: usize,
    spill: crate::HashAggSpill<'mcx>,
    batches_used: &mut i32,
) -> PgResult<()> {
    let used_bits = (32 - spill.shift) as u32;
    let tapeset = h.tapeset.as_mut().expect("spill has a tapeset");
    for i in 0..spill.npartitions {
        if spill.ntuples[i] == 0 {
            continue;
        }
        let cardinality = spill.hll_card[i].estimate();
        tapeset.rewind_for_read(
            spill.partitions[i],
            crate::HASHAGG_READ_BUFFER_SIZE as usize,
        )?;
        h.hash_batches.push(HashAggBatchGs {
            setno,
            input_tape: spill.partitions[i],
            used_bits,
            input_card: cardinality,
        });
        *batches_used += 1;
    }
    Ok(())
}

pub(crate) fn hashagg_finish_initial_spills_gs<'mcx>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    let id = node.plan.plan.plan_node_id;
    let gs = node.gsets.as_mut().unwrap();
    let h = gs.hash.as_mut().unwrap();
    let mut total_npartitions = 0usize;
    let numsets = h.perhash.len();
    let mut batches_used = 0i32;
    for setno in 0..numsets {
        if let Some(spill) = h.perhash[setno].spill.take() {
            total_npartitions += spill.npartitions;
            spill_finish_gs(h, setno, spill, &mut batches_used)?;
        }
    }
    if batches_used > 0 {
        let ai = crate::agg_instrumentation(estate, id);
        ai.hash_batches_used += batches_used;
    }
    update_hash_metrics(node, estate, false, total_npartitions);
    node.gsets
        .as_mut()
        .unwrap()
        .hash
        .as_mut()
        .unwrap()
        .spill_mode = false;
    Ok(())
}

// agg_refill_hash_table (nodeAgg.c), grouping-sets form: false = no more spilled batches anywhere.
pub(crate) fn agg_refill_hash_table_gs<'mcx>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<bool> {
    let mcx = estate.es_query_cxt;
    let batch = {
        let gs = node.gsets.as_mut().unwrap();
        let h = gs.hash.as_mut().unwrap();
        let Some(batch) = h.hash_batches.pop() else {
            return Ok(false);
        };
        let (mem_limit, ngroups_limit, _) =
            crate::hash_agg_set_limits(h.hashentrysize, batch.input_card, batch.used_bits);
        h.hash_mem_limit = mem_limit;
        h.hash_ngroups_limit = ngroups_limit;
        for ph in h.perhash.iter_mut() {
            ph.hashtable.reset();
            // Every set's table (not just this batch's) is wiped here (C: ResetTupleHashTable for
            // setno in 0..num_hashes).
            ph.hashiter = 0;
        }
        h.hash_ngroups_current = 0;
        debug_assert!(h.perhash[batch.setno].spill.is_none());
        batch
    };
    // SAFETY: sole access path to the node during the reset (C's
    // ReScanExprContext(hashcontext)+MemoryContextReset(hash_tablecxt), one shared aggcontext
    // here).
    unsafe { node.agg_node.as_mut() }.reset();
    ::mcx::release_retained();

    let setno = batch.setno;
    loop {
        // agg_refill_hash_table (nodeAgg.c:2754): loop-top CHECK_FOR_INTERRUPTS.
        crate::check_for_interrupts()?;
        let advance = {
            let AggStateData {
                gsets,
                trans_init,
                trans_typ,
                agg_node,
                ..
            } = node;
            let gs = &mut **gsets.as_mut().unwrap();
            let h = &mut *gs.hash.as_mut().unwrap();
            let HashSetsState {
                perhash,
                tapeset,
                rslot,
                read_buf,
                spill_mode,
                ..
            } = h;
            let tapeset = tapeset.as_mut().expect("batches imply a tapeset");
            let Some(hash) = crate::hashagg_batch_read(tapeset, batch.input_tape, read_buf)? else {
                break;
            };
            let tup = NonNull::new(
                read_buf
                    .as_mut_ptr()
                    .cast::<::types_tuple::htup::MinimalTupleData>(),
            )
            .expect("read_buf is non-null");
            // SAFETY: the image stays live in read_buf until the next read.
            unsafe { exectuples::exec_store_minimal_tuple_ptr(rslot, mcx, tup) };
            let ph = &mut perhash[setno];
            exectuples::slot_getsomeattrs(rslot, ph.largest_grp_col_idx);
            exectuples::exec_clear_tuple(&mut ph.hashslot, mcx);
            {
                let src = rslot.base();
                let dst = ph.hashslot.base_mut();
                for (i, &attno) in ph.hash_grp_col_idx_input.iter().enumerate() {
                    let v = (attno - 1) as usize;
                    dst.tts_values[i] = src.tts_values[v];
                    dst.tts_isnull[i] = src.tts_isnull[v];
                }
            }
            exectuples::exec_store_virtual_tuple(&mut ph.hashslot);
            // SAFETY: read of the once-allocated node; no &mut is live to it.
            let table_mcx = unsafe { agg_node.as_ref() }.aggcontext();
            let use_table = !*spill_mode;
            let (ix, isnew) =
                ph.hashtable
                    .lookup(&mut ph.hashslot, hash, use_table.then_some(table_mcx), mcx)?;
            match ix {
                Some(ix) => {
                    if isnew {
                        initialize_hash_entry_gs(
                            h, setno, ix, trans_init, trans_typ, table_mcx, mcx,
                        )?;
                    } else if !trans_init.is_empty() {
                        let ph = &mut h.perhash[setno];
                        let pergroup = ph
                            .hashtable
                            .entry_additional(ix)
                            .expect("numtrans > 0 tables carry additional space")
                            .cast::<AggPerGroup>();
                        // SAFETY: once-allocated cell the trans steps read.
                        unsafe { ph.cell.write(pergroup) };
                    }
                    true
                }
                None => {
                    spill_tuple_gs(h, setno, batch.used_bits, None, hash, mcx)?;
                    false
                }
            }
        };
        if advance {
            let tmpcontext = node.tmpcontext;
            let AggStateData { gsets, .. } = node;
            let gs = &mut **gsets.as_mut().unwrap();
            let h = &mut *gs.hash.as_mut().unwrap();
            let HashSetsState { perhash, rslot, .. } = h;
            let ph = &mut perhash[setno];
            if crate::trans_needs_driver(&ph.refill_trans) {
                ::executils::exec_eval_expr_with_subplans_outer(
                    &mut ph.refill_trans,
                    rslot,
                    estate,
                    tmpcontext,
                )?;
            } else {
                let mut slots = EvalSlots {
                    scan: None,
                    inner: None,
                    outer: Some(rslot),
                };
                exec_eval_expr(&mut ph.refill_trans, &mut slots)?;
            }
        }
        estate.reset_expr_context(node.tmpcontext);
    }

    let id = node.plan.plan.plan_node_id;
    let gs = node.gsets.as_mut().unwrap();
    let h = gs.hash.as_mut().unwrap();
    h.tapeset.as_mut().unwrap().close_tape(batch.input_tape);
    let spilled = h.perhash[setno].spill.take();
    let npartitions = spilled.as_ref().map_or(0, |s| s.npartitions);
    if let Some(spill) = spilled {
        let mut batches_used = 0i32;
        spill_finish_gs(h, setno, spill, &mut batches_used)?;
        if batches_used > 0 {
            let ai = crate::agg_instrumentation(estate, id);
            ai.hash_batches_used += batches_used;
        }
    }
    update_hash_metrics(node, estate, true, npartitions);
    let gs = node.gsets.as_mut().unwrap();
    let h = gs.hash.as_mut().unwrap();
    h.spill_mode = false;
    h.current_set = setno;
    h.perhash[setno].hashiter = 0;
    Ok(true)
}
