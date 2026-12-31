//! Grouping sets over sorted input, one phase after another (nodeAgg.c, agg_retrieve_direct).

mod drain;
pub(crate) use drain::*;

use super::*;

// C initialize_phase: swap sort_out into sort_in (performing the sort) and
// open the next phase's tuplesort when one follows.
pub(crate) fn initialize_phase(gs: &mut GroupingSetsState<'_>, newphase: usize) -> PgResult<()> {
    debug_assert!(newphase == 0 || newphase == gs.current_phase + 1);
    gs.sort_in = None;
    if newphase == 0 {
        gs.sort_out = None;
    } else {
        let mut ts = gs
            .sort_out
            .take()
            .expect("previous phase fed the next phase's sort");
        ts.performsort()?;
        gs.sort_in = Some(ts);
    }
    if newphase + 1 < gs.phases.len() {
        let sortnode = gs.phases[newphase + 1]
            .sortnode
            .expect("chain Agg without a Sort (init checked)");
        let work_mem = init_small::globals::work_mem();
        gs.sort_out = Some(Tuplesort::begin_heap(
            gs.sort_desc
                .clone()
                .expect("chained grouping sets carry the outer result type"),
            sortnode.sortColIdx,
            sortnode.sortOperators,
            sortnode.collations,
            sortnode.nullsFirst,
            work_mem,
            TUPLESORT_NONE,
        )?);
    }
    gs.current_phase = newphase;
    Ok(())
}

pub(crate) enum Fetched {
    Outer(ExecSlotId),
    Sorted,
}

pub(crate) fn fetch_input_tuple<'mcx, F>(
    gs: &mut GroupingSetsState<'mcx>,
    estate: &mut EStateData<'mcx>,
    fetch_outer: &mut F,
) -> PgResult<Option<Fetched>>
where
    F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
{
    let mcx = estate.es_query_cxt;
    if gs.sort_in.is_some() {
        let GroupingSetsState {
            sort_in,
            sort_out,
            sort_slot,
            ..
        } = gs;
        // fetch_input_tuple (nodeAgg.c:556): the sorted path has no child
        // node to supply cancel points.
        crate::check_for_interrupts()?;
        if !sort_in
            .as_mut()
            .unwrap()
            .gettupleslot(true, false, sort_slot, mcx)?
        {
            return Ok(None);
        }
        if let Some(out) = sort_out.as_mut() {
            out.puttupleslot(sort_slot, mcx)?;
        }
        Ok(Some(Fetched::Sorted))
    } else {
        match fetch_outer(estate)? {
            None => Ok(None),
            Some(id) => {
                if let Some(out) = gs.sort_out.as_mut() {
                    out.puttupleslot(estate.slot_mut(id), mcx)?;
                }
                Ok(Some(Fetched::Outer(id)))
            }
        }
    }
}

pub(crate) fn prepare_projection_slot<'mcx>(gs: &mut GroupingSetsState<'mcx>, current_set: usize) {
    let phase = &gs.phases[gs.current_phase];
    let grouped = &phase.grouped_cols[current_set];
    // SAFETY: once-allocated cell.
    unsafe {
        gs.grouped_cols_cell.write(GroupedColsCell {
            ptr: grouped.as_ptr(),
            len: grouped.len(),
        })
    };
    if !gs.first_stored {
        exectuples::exec_store_all_null_tuple(&mut gs.first_slot, gs.slot_mcx);
        return;
    }
    if let Some(&max_col) = gs.all_grouped_cols_desc.first() {
        exectuples::slot_getsomeattrs(&mut gs.first_slot, max_col as i32);
        let base = gs.first_slot.base_mut();
        for &attnum in gs.all_grouped_cols_desc.iter() {
            if !grouped.contains(&attnum) {
                base.tts_isnull[(attnum - 1) as usize] = true;
            }
        }
    }
}

pub(crate) fn initialize_aggregates_sets(
    node: &mut AggStateData<'_>,
    num_reset: usize,
) -> PgResult<()> {
    for setno in 0..num_reset {
        // Grouping sets never admit set-mode (init gates on
        // !has_grouping_sets), so force is always false here.
        crate::restart_pertrans_sortstates(&mut node.pertrans_sort, setno)
            .expect("sortstate restart");
    }
    // SAFETY: read of the once-allocated node; no &mut is live to it.
    let agg = unsafe { node.agg_node.as_ref() };
    let gs = node.gsets.as_mut().expect("grouping-sets retrieve");
    for setno in 0..num_reset {
        agg.select_set(Some(setno));
        let aggctx = agg.aggcontext();
        let base = gs.pergroup_bases[setno];
        for (transno, init) in node.trans_init.iter().enumerate() {
            let typ = node.trans_typ[transno];
            let value = if !init.isnull && !typ.byval {
                // SAFETY: node-lifetime initval datum copied per set into the aggcontext (C
                // initialize_aggregate's datumCopy in curaggcontext memory).
                unsafe { ::execexpr::agg_datum_copy(aggctx, init.value, typ.len)? }
            } else {
                init.value
            };
            // SAFETY: transno < numtrans slots of the once-allocated per-set array.
            unsafe {
                base.as_ptr().add(transno).write(AggPerGroup {
                    trans_value: value,
                    trans_value_is_null: init.isnull,
                    no_trans_value: init.isnull,
                });
            }
        }
    }
    agg.select_set(None);
    Ok(())
}

pub(crate) fn agg_retrieve_grouping_sets<'mcx, F>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
    fetch_outer: &mut F,
) -> PgResult<Option<ExecSlotId>>
where
    F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
{
    let mcx = estate.es_query_cxt;
    'outer: while !node.agg_done {
        estate.reset_expr_context(node.ps_ExprContext);

        let (num_grouping_sets, num_reset) = {
            let gs = node.gsets.as_ref().unwrap();
            let n = gs.phases[gs.current_phase].numsets.max(1);
            let r = if gs.projected_set >= 0 && (gs.projected_set as usize) < n {
                gs.projected_set as usize + 1
            } else {
                n
            };
            (n, r)
        };
        for setno in 0..num_reset {
            // SAFETY: the groups these sets held are projected, and their row was handed on before this call.
            unsafe { node.agg_node.as_ref() }.reset_set(setno);
        }

        let mut switch_to_hash = false;
        {
            let gs = node.gsets.as_mut().unwrap();
            if gs.input_done && gs.projected_set >= num_grouping_sets as i32 - 1 {
                if gs.current_phase < gs.phases.len() - 1 {
                    let next = gs.current_phase + 1;
                    initialize_phase(gs, next)?;
                    gs.input_done = false;
                    gs.projected_set = -1;
                    gs.first_stored = false;
                    continue 'outer;
                }
                if gs.mixed {
                    // Sorted phases done, hash tables full: output those.
                    gs.in_hash_mode = true;
                    gs.sort_in = None;
                    gs.sort_out = None;
                    let h = gs.hash.as_mut().expect("mixed grouping sets");
                    h.table_filled = true;
                    h.current_set = 0;
                    for ph in h.perhash.iter_mut() {
                        ph.hashiter = 0;
                    }
                    switch_to_hash = true;
                } else {
                    node.agg_done = true;
                    break;
                }
            }
        }
        if switch_to_hash {
            // No metrics update here: C's mixed agg records hash metrics only via
            // hashagg_finish_initial_spills / batch processing, both of which require at least one
            // input tuple to have been processed during phase 1 (nodeAgg.c:2545-2553).
            return agg_retrieve_hash_table(node, estate);
        }

        let boundary = {
            let gs = node.gsets.as_mut().unwrap();
            let phase = &gs.phases[gs.current_phase];
            let next_set_size =
                if gs.projected_set >= 0 && (gs.projected_set as usize) < num_grouping_sets - 1 {
                    phase.gset_lengths[gs.projected_set as usize + 1]
                } else {
                    0
                };
            if gs.input_done {
                true
            } else if phase.aggstrategy != AGG_PLAIN
                && gs.projected_set != -1
                && (gs.projected_set as usize) < num_grouping_sets - 1
                && next_set_size > 0
            {
                debug_assert!(gs.have_pending);
                let GroupingSetsState {
                    phases,
                    first_slot,
                    pending_slot,
                    current_phase,
                    ..
                } = &mut **gs;
                let eq = phases[*current_phase].eqfunctions[next_set_size - 1]
                    .as_mut()
                    .expect("eqfunctions built for every set length");
                let mut slots = EvalSlots {
                    scan: None,
                    inner: Some(first_slot),
                    outer: Some(pending_slot),
                };
                !exec_qual(Some(eq), &mut slots)?
            } else {
                false
            }
        };

        if boundary {
            let gs = node.gsets.as_mut().unwrap();
            gs.projected_set += 1;
            debug_assert!((gs.projected_set as usize) < num_grouping_sets);
        } else {
            {
                let gs = node.gsets.as_mut().unwrap();
                gs.projected_set = 0;
            }
            let mut have_group = true;
            let pending = node.gsets.as_ref().unwrap().have_pending;
            if pending {
                let gs = node.gsets.as_mut().unwrap();
                let GroupingSetsState {
                    first_slot,
                    pending_slot,
                    ..
                } = &mut **gs;
                core::mem::swap(first_slot, pending_slot);
                gs.have_pending = false;
                gs.first_stored = true;
            } else {
                match fetch_input_tuple(node.gsets.as_mut().unwrap(), estate, fetch_outer)? {
                    Some(fetched) => {
                        copy_into_first(node, estate, fetched)?;
                    }
                    None => {
                        // Empty input: project only the zero-size sets.
                        let gs = node.gsets.as_mut().unwrap();
                        gs.input_done = true;
                        gs.first_stored = false;
                        let mut proj = gs.projected_set as usize;
                        let lengths = &gs.phases[gs.current_phase].gset_lengths;
                        while lengths[proj] > 0 {
                            proj += 1;
                            if proj >= num_grouping_sets {
                                break;
                            }
                        }
                        gs.projected_set = proj as i32;
                        if proj >= num_grouping_sets {
                            continue 'outer;
                        }
                        have_group = false;
                    }
                }
            }
            initialize_aggregates_sets(node, num_reset)?;
            if have_group {
                drain_group(node, estate, fetch_outer)?;
            }
        }

        let current_set = node.gsets.as_ref().unwrap().projected_set as usize;
        prepare_projection_slot(node.gsets.as_mut().unwrap(), current_set);
        let pergroup = node.gsets.as_ref().unwrap().pergroup_bases[current_set];
        // SAFETY: once-allocated node, read only.
        unsafe { node.agg_node.as_ref() }.select_set(Some(current_set));
        crate::process_ordered_aggregates_set(node, estate, current_set, pergroup)?;
        crate::finalize_aggregates(node, estate, pergroup)?;
        // SAFETY: as above.
        unsafe { node.agg_node.as_ref() }.select_set(None);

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
            let gs = gsets.as_mut().unwrap();
            if !::executils::exec_qual_with_subplans_outer(
                qual.as_deref_mut(),
                &mut gs.first_slot,
                estate,
                ecxt,
            )? {
                estate.instr_count_filtered1(instr_idx);
                continue;
            }
            ::executils::exec_project_with_subplans_outer(
                proj,
                &mut gs.first_slot,
                estate,
                ecxt,
                result,
            )?;
            return Ok(Some(result));
        }
        {
            let AggStateData { gsets, qual, .. } = node;
            let gs = gsets.as_mut().unwrap();
            let mut slots = EvalSlots {
                scan: None,
                inner: None,
                outer: Some(&mut gs.first_slot),
            };
            if !exec_qual(qual.as_deref_mut(), &mut slots)? {
                estate.instr_count_filtered1(node.instr_idx);
                continue;
            }
        }
        let result_slot = estate.slot_mut(node.ps_ResultTupleSlot);
        let gs = node.gsets.as_mut().unwrap();
        let mut slots = EvalSlots {
            scan: None,
            inner: None,
            outer: Some(&mut gs.first_slot),
        };
        exec_project(&mut node.proj, &mut slots, result_slot, mcx)?;
        return Ok(Some(node.ps_ResultTupleSlot));
    }
    Ok(None)
}
