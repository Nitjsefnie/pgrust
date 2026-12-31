//! Groups past the memory: tuples written out and read back (nodeAgg.c, hashagg_*).

use super::*;

pub(super) const HASHAGG_HLL_BIT_WIDTH: u8 = 5;

// hash_agg_check_limits + hash_agg_enter_spill_mode (nodeAgg.c).
pub(super) fn hash_agg_check_limits<'mcx>(
    ph: &mut PerHashData<'mcx>,
    aggctx: ::mcx::Mcx<'_>,
    mcx: ::mcx::Mcx<'mcx>,
) -> PgResult<()> {
    let ngroups = ph.hash_ngroups_current;
    let meta_mem = ph.hashtable.meta_mem();
    let entry_mem = ph.table_ctx.subtree_allocated();
    let tval_mem = aggctx.context().subtree_allocated();
    let total_mem = meta_mem + entry_mem + tval_mem;
    if ngroups > 0 && (total_mem > ph.hash_mem_limit || ngroups > ph.hash_ngroups_limit) {
        ph.spill.mode = true;
        if !ph.spill.ever_spilled {
            ph.spill.ever_spilled = true;
            ph.spill.tapeset = Some(LogicalTapeSet::create(mcx, true)?);
        }
        ::mcx::release_retained();
    }
    Ok(())
}

// initialize_hash_entry (nodeAgg.c): count the group, maybe enter spill mode, then seed the entry's
// pergroup array.
#[inline(never)]
pub(super) fn initialize_hash_entry<'mcx>(
    ph: &mut PerHashData<'mcx>,
    trans_init: &[NullableDatum],
    trans_typ: &[TransTyp],
    agg_node: NonNull<AggStateNode>,
    ix: u32,
    mcx: ::mcx::Mcx<'mcx>,
) -> PgResult<()> {
    ph.hash_ngroups_current += 1;
    // SAFETY: read of the once-allocated node; no &mut is live to it.
    let aggctx = unsafe { agg_node.as_ref() }.aggcontext();
    hash_agg_check_limits(ph, aggctx, mcx)?;
    if trans_init.is_empty() {
        return Ok(());
    }
    let pergroup = ph
        .hashtable
        .entry_additional(ix)
        .expect("numtrans > 0 tables carry additional space")
        .cast::<AggPerGroup>();
    for (transno, init) in trans_init.iter().enumerate() {
        let typ = trans_typ[transno];
        let value = if !init.isnull && !typ.byval {
            // SAFETY: node-lifetime initval datum copied into the aggcontext (C
            // initialize_aggregate's datumCopy in curaggcontext memory).
            unsafe { ::execexpr::agg_datum_copy(aggctx, init.value, typ.len)? }
        } else {
            init.value
        };
        // SAFETY: the entry's additional block holds numtrans AggPerGroup slots, zeroed at
        // creation (execgrouping contract).
        unsafe {
            pergroup.as_ptr().add(transno).write(AggPerGroup {
                trans_value: value,
                trans_value_is_null: init.isnull,
                no_trans_value: init.isnull,
            });
        }
    }
    // SAFETY: the cell is a once-allocated live slot the trans steps read.
    unsafe { ph.pergroup_cell.write(pergroup) };
    Ok(())
}

// hashagg_spill_init (nodeAgg.c).
#[cold]
#[inline(never)]
pub(super) fn hashagg_spill_init<'mcx>(
    mcx: ::mcx::Mcx<'mcx>,
    tapeset: &mut LogicalTapeSet<'mcx>,
    used_bits: u32,
    input_groups: f64,
    hashentrysize: f64,
) -> PgResult<HashAggSpill<'mcx>> {
    let (npartitions, partition_bits) =
        hash_choose_num_partitions(input_groups, hashentrysize, used_bits);
    let mut partitions: PgVec<'mcx, TapeIdx> = vec_with_capacity_in(mcx, npartitions)?;
    for _ in 0..npartitions {
        partitions.push(tapeset.create_tape());
    }
    let mut ntuples: PgVec<'mcx, i64> = vec_with_capacity_in(mcx, npartitions)?;
    ntuples.resize(npartitions, 0);
    let mut hll_card: PgVec<'mcx, HyperLogLog32> = PgVec::new_in(mcx);
    hll_card
        .try_reserve(npartitions)
        .map_err(|_| mcx.oom(npartitions * core::mem::size_of::<HyperLogLog32>()))?;
    for _ in 0..npartitions {
        hll_card.push(HyperLogLog32::new(HASHAGG_HLL_BIT_WIDTH));
    }
    let shift = 32 - used_bits as i32 - partition_bits as i32;
    let mask = if shift < 32 {
        ((npartitions - 1) as u32) << shift
    } else {
        0
    };
    Ok(HashAggSpill {
        npartitions,
        partitions,
        ntuples,
        hll_card,
        mask,
        shift,
    })
}

// hashagg_spill_tuple (nodeAgg.c).
#[cold]
#[inline(never)]
pub(super) fn hashagg_spill_tuple<'mcx>(
    ss: &mut HashSpillState<'mcx>,
    input: Option<&mut SlotData<'mcx>>,
    hash: u32,
    mcx: ::mcx::Mcx<'mcx>,
) -> PgResult<()> {
    let HashSpillState {
        spill,
        tapeset,
        wslot,
        rslot,
        all_cols_needed,
        max_colno_needed,
        colnos_needed,
        tmp_ctx,
        input_card,
        used_bits,
        hashentrysize,
        ..
    } = ss;
    let tapeset = tapeset.as_mut().expect("spill mode has a tapeset");
    if spill.is_none() {
        *spill = Some(hashagg_spill_init(
            mcx,
            tapeset,
            *used_bits,
            *input_card,
            *hashentrysize,
        )?);
    }
    let spill = spill.as_mut().unwrap();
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

#[track_caller]
#[cold]
#[inline(never)]
pub(super) fn tape_eof_error(requested: usize, got: usize) -> Box<PgError> {
    // hashagg_batch_read (nodeAgg.c:3128): errcode_for_file_access() + errmsg_internal (C prints
    // the LogicalTape pointer, which has no stable rendering here).
    Box::new(
        ::elog::ereport(::types_error::ERROR)
            .errcode_for_file_access()
            .errmsg_internal(format!(
                "unexpected EOF for hashagg batch tape: requested {requested} bytes, read {got} bytes"
            ))
            .into_error(),
    )
}

// hashagg_batch_read (nodeAgg.c): None = tape exhausted.
pub(super) fn hashagg_batch_read(
    tapeset: &mut LogicalTapeSet<'_>,
    tape: TapeIdx,
    read_buf: &mut PgVec<'_, u64>,
) -> PgResult<Option<u32>> {
    let mut word = [0u8; 4];
    let n = tapeset.read(tape, &mut word)?;
    if n == 0 {
        return Ok(None);
    }
    if n != 4 {
        return Err(tape_eof_error(4, n));
    }
    let hash = u32::from_ne_bytes(word);
    let n = tapeset.read(tape, &mut word)?;
    if n != 4 {
        return Err(tape_eof_error(4, n));
    }
    let t_len = u32::from_ne_bytes(word) as usize;
    assert!(
        t_len >= 4,
        "hashagg batch tuple shorter than its length word"
    );
    read_buf.clear();
    ::mcx::pgvec_resize(read_buf, t_len.div_ceil(8), 0)?;
    // SAFETY: t_len <= the freshly-sized buffer's bytes.
    let bytes =
        unsafe { core::slice::from_raw_parts_mut(read_buf.as_mut_ptr().cast::<u8>(), t_len) };
    bytes[..4].copy_from_slice(&(t_len as u32).to_ne_bytes());
    let n = tapeset.read(tape, &mut bytes[4..])?;
    if n != t_len - 4 {
        return Err(tape_eof_error(t_len - 4, n));
    }
    Ok(Some(hash))
}

// hashagg_spill_finish (nodeAgg.c).
pub(super) fn hashagg_spill_finish<'mcx>(
    ss: &mut HashSpillState<'mcx>,
    spill: HashAggSpill<'mcx>,
    batches_used: &mut i32,
) -> PgResult<()> {
    let used_bits = (32 - spill.shift) as u32;
    let tapeset = ss.tapeset.as_mut().expect("spill has a tapeset");
    for i in 0..spill.npartitions {
        if spill.ntuples[i] == 0 {
            continue;
        }
        let cardinality = spill.hll_card[i].estimate();
        tapeset.rewind_for_read(spill.partitions[i], HASHAGG_READ_BUFFER_SIZE as usize)?;
        ss.batches.push(HashAggBatch {
            input_tape: spill.partitions[i],
            used_bits,
            input_card: cardinality,
        });
        *batches_used += 1;
    }
    Ok(())
}

// hashagg_finish_initial_spills (nodeAgg.c).
pub(super) fn hashagg_finish_initial_spills<'mcx>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    let id = node.plan.plan.plan_node_id;
    let ph = node.perhash.as_mut().expect("hashed Agg has perhash");
    let mut total_npartitions = 0usize;
    if let Some(spill) = ph.spill.spill.take() {
        total_npartitions = spill.npartitions;
        let ai = agg_instrumentation(estate, id);
        hashagg_spill_finish(&mut ph.spill, spill, &mut ai.hash_batches_used)?;
    }
    hash_agg_update_metrics(node, estate, false, total_npartitions);
    node.perhash.as_mut().unwrap().spill.mode = false;
    Ok(())
}

// hashagg_reset_spill_state (nodeAgg.c).
pub(super) fn hashagg_reset_spill_state(ph: &mut PerHashData<'_>, input_card: f64) {
    let ss = &mut ph.spill;
    ss.spill = None;
    ss.batches.clear();
    if let Some(ts) = ss.tapeset.take() {
        ts.close().expect("hashagg tapeset close");
    }
    ss.input_card = input_card;
    ss.used_bits = 0;
    if ph.spill.ever_spilled {
        // A finished spill pass leaves batch-sized freed segments retained by mimalloc.
        ::mcx::release_retained();
    }
}

pub(super) fn agg_instrumentation<'a>(
    estate: &'a mut EStateData<'_>,
    id: i32,
) -> &'a mut ::types_core::instrument::AggregateInstrumentation {
    estate
        .es_agg_instrumentation
        .iter_mut()
        .find_map(|(i, ai)| (*i == id).then_some(ai))
        .expect("init_perhash published this node's metrics")
}

// agg_refill_hash_table (nodeAgg.c): false = input exhausted.
pub(super) fn agg_refill_hash_table<'mcx>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<bool> {
    let mcx = estate.es_query_cxt;
    let batch = {
        let ph = node.perhash.as_mut().expect("hashed Agg has perhash");
        let Some(batch) = ph.spill.batches.pop() else {
            return Ok(false);
        };
        let (mem_limit, ngroups_limit, _) =
            hash_agg_set_limits(ph.spill.hashentrysize, batch.input_card, batch.used_bits);
        ph.hash_mem_limit = mem_limit;
        ph.hash_ngroups_limit = ngroups_limit;
        ph.hashtable.reset();
        ph.table_ctx.reset();
        ph.hash_ngroups_current = 0;
        ph.spill.input_card = batch.input_card;
        ph.spill.used_bits = batch.used_bits;
        debug_assert!(ph.spill.spill.is_none());
        batch
    };
    // SAFETY: sole access path to the node during the reset (C's ReScanExprContext(hashcontext)).
    unsafe { node.agg_node.as_mut() }.reset();
    // Batch boundary just freed up to a full hash_mem of table memory.
    ::mcx::release_retained();

    loop {
        if init_small::globals::InterruptPending() {
            postgres_seams::check_for_interrupts::call()?;
        }
        let advance = {
            let AggStateData {
                perhash,
                trans_init,
                trans_typ,
                agg_node,
                ..
            } = node;
            let ph = perhash.as_mut().unwrap();
            let got = hashagg_batch_read(
                ph.spill.tapeset.as_mut().expect("batches imply a tapeset"),
                batch.input_tape,
                &mut ph.spill.read_buf,
            )?;
            let Some(hash) = got else {
                break;
            };
            let tup = NonNull::new(ph.spill.read_buf.as_mut_ptr().cast::<MinimalTupleData>())
                .expect("read_buf is non-null");
            // SAFETY: the image stays live in read_buf until the next read.
            unsafe { exectuples::exec_store_minimal_tuple_ptr(&mut ph.spill.rslot, mcx, tup) };
            {
                let PerHashData {
                    hashslot,
                    hash_grp_col_idx_input,
                    largest_grp_col_idx,
                    spill,
                    ..
                } = &mut *ph;
                prepare_hash_slot(
                    hashslot,
                    hash_grp_col_idx_input,
                    *largest_grp_col_idx,
                    &mut spill.rslot,
                    mcx,
                );
            }
            let table_mcx = ph.table_ctx.mcx();
            let use_table = !ph.spill.mode;
            let (ix, isnew) =
                ph.hashtable
                    .lookup(&mut ph.hashslot, hash, use_table.then_some(table_mcx), mcx)?;
            match ix {
                Some(ix) => {
                    if isnew {
                        initialize_hash_entry(ph, trans_init, trans_typ, *agg_node, ix, mcx)?;
                    } else if !trans_init.is_empty() {
                        let pergroup = ph
                            .hashtable
                            .entry_additional(ix)
                            .expect("numtrans > 0 tables carry additional space")
                            .cast::<AggPerGroup>();
                        // SAFETY: once-allocated live cell the trans steps read.
                        unsafe { ph.pergroup_cell.write(pergroup) };
                    }
                    true
                }
                None => {
                    hashagg_spill_tuple(&mut ph.spill, None, hash, mcx)?;
                    false
                }
            }
        };
        if advance {
            let tmpcontext = node.tmpcontext;
            let AggStateData {
                perhash, evaltrans, ..
            } = node;
            let ph = perhash.as_mut().unwrap();
            let et = evaltrans.as_mut().unwrap();
            if trans_needs_driver(et) {
                ::executils::exec_eval_expr_with_subplans_outer(
                    et,
                    &mut ph.spill.rslot,
                    estate,
                    tmpcontext,
                )?;
            } else {
                let mut slots = EvalSlots {
                    scan: None,
                    inner: None,
                    outer: Some(&mut ph.spill.rslot),
                };
                exec_eval_expr(et, &mut slots)?;
            }
        }
        estate.reset_expr_context(node.tmpcontext);
    }

    let id = node.plan.plan.plan_node_id;
    let ph = node.perhash.as_mut().unwrap();
    ph.spill
        .tapeset
        .as_mut()
        .unwrap()
        .close_tape(batch.input_tape);
    let spilled = ph.spill.spill.take();
    let npartitions = spilled.as_ref().map_or(0, |s| s.npartitions);
    if let Some(spill) = spilled {
        let ai = agg_instrumentation(estate, id);
        hashagg_spill_finish(&mut ph.spill, spill, &mut ai.hash_batches_used)?;
    }
    hash_agg_update_metrics(node, estate, true, npartitions);
    let ph = node.perhash.as_mut().unwrap();
    ph.spill.mode = false;
    ph.hashiter = 0;
    Ok(true)
}
