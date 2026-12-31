//! ExecWindowAgg, its end and its rescan (nodeWindowAgg.c).

use super::*;

/// `ExecWindowAgg`.
pub fn exec_window_agg<'mcx, F>(
    state: &mut WindowAggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
    mut fetch_outer: F,
) -> PgResult<Option<ExecSlotId>>
where
    F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
{
    if init_small::globals::InterruptPending() {
        postgres_seams::check_for_interrupts::call()?;
    }
    if state.status == WaStatus::Done {
        return Ok(None);
    }
    if state.all_first {
        state.calculate_frame_offsets(estate)?;
    }
    let fetch = &mut fetch_outer;

    // The runCondition or qual may filter tuples: loop until one survives.
    loop {
        if state.next_partition {
            state.begin_partition(estate, fetch)?;
        } else {
            state.currentpos += 1;
            state.framehead_valid = false;
            state.frametail_valid = false;
        }
        state.spool_tuples(estate, fetch, state.currentpos)?;
        if state.partition_spooled && state.currentpos >= state.spooled_rows {
            state.release_partition(estate);
            if state.more_partitions {
                state.begin_partition(estate, fetch)?;
                debug_assert!(state.spooled_rows > 0);
                state.status = WaStatus::Run;
            } else {
                state.status = WaStatus::Done;
                return Ok(None);
            }
        }

        estate.reset_expr_context(state.ps_ExprContext);

        {
            let mcx = estate.es_query_cxt;
            if state.frameOptions
                & (FRAMEOPTION_GROUPS | FRAMEOPTION_EXCLUDE_GROUP | FRAMEOPTION_EXCLUDE_TIES)
                != 0
                && state.currentpos > 0
            {
                {
                    let WindowAggStateData {
                        ref mut temp_slot_2,
                        ref mut scan_slot,
                        ..
                    } = *state;
                    exectuples::exec_copy_slot(temp_slot_2, scan_slot, mcx, mcx)?;
                }
                {
                    let buffer = state.buffer.as_mut().unwrap();
                    buffer.select_read_pointer(0)?;
                    if !buffer.gettupleslot(true, true, &mut state.scan_slot, mcx)? {
                        return Err(end_of_tuplestore());
                    }
                }
                let peers = {
                    let WindowAggStateData {
                        ref mut temp_slot_2,
                        ref mut scan_slot,
                        ref mut ord_eq,
                        tmpcontext,
                        ..
                    } = *state;
                    WindowAggStateData::are_peers(
                        estate,
                        ord_eq.as_deref_mut(),
                        tmpcontext,
                        temp_slot_2,
                        scan_slot,
                    )?
                };
                if !peers {
                    state.currentgroup += 1;
                    state.groupheadpos = state.currentpos;
                    state.grouptail_valid = false;
                }
                exectuples::exec_clear_tuple(&mut state.temp_slot_2, mcx);
            } else {
                let buffer = state.buffer.as_mut().unwrap();
                buffer.select_read_pointer(0)?;
                if !buffer.gettupleslot(true, true, &mut state.scan_slot, mcx)? {
                    return Err(end_of_tuplestore());
                }
            }
        }

        if state.status == WaStatus::Run {
            for i in 0..state.perfunc.len() {
                if !matches!(state.perfunc[i].kind, WfKind::PlainAgg { .. }) {
                    state.eval_windowfunction(estate, fetch, i)?;
                }
            }
            if state.numaggs > 0 {
                if state.default_frame {
                    state.eval_windowaggregates_default(estate, fetch)?;
                } else {
                    state.eval_windowaggregates_framed(estate, fetch)?;
                }
            }
        }
        // nodeWindowAgg.c:2376-2385: the auxiliary boundary read pointers
        // are forced up to date so tuplestore_trim can discard consumed rows.
        if state.framehead_ptr >= 0 {
            state.update_frameheadpos(estate, fetch)?;
        }
        if state.frametail_ptr >= 0 {
            state.update_frametailpos(estate, fetch)?;
        }
        if state.grouptail_ptr >= 0 {
            state.update_grouptailpos(estate, fetch)?;
        }
        state.buffer.as_mut().unwrap().trim();

        if expr_needs_driver(&state.proj) {
            let ecxt = state.ps_ExprContext;
            let result = state.ps_ResultTupleSlot;
            let WindowAggStateData {
                ref mut proj,
                ref mut scan_slot,
                ..
            } = *state;
            ::executils::exec_project_with_subplans_outer(proj, scan_slot, estate, ecxt, result)?;
        } else {
            let mcx = estate.es_query_cxt;
            let result_slot = estate.slot_mut(state.ps_ResultTupleSlot);
            let mut slots = EvalSlots {
                scan: None,
                inner: None,
                outer: Some(&mut state.scan_slot),
            };
            exec_project(&mut state.proj, &mut slots, result_slot, mcx)?;
        }

        if state.status == WaStatus::Run {
            let result_id = state.ps_ResultTupleSlot;
            let ecxt = state.ps_ExprContext;
            let rc_pass = {
                let WindowAggStateData {
                    ref mut runcondition,
                    ref mut scan_slot,
                    ..
                } = *state;
                exec_window_result_qual(
                    runcondition.as_deref_mut(),
                    estate,
                    ecxt,
                    result_id,
                    scan_slot,
                )?
            };
            if !rc_pass {
                if state.use_pass_through {
                    // NULLify stale (possibly by-ref) results; the planner
                    // guarantees strict runcondition quals, so the top
                    // window filters these NULLs out.
                    let numfuncs = state.perfunc.len();
                    for wfuncno in 0..numfuncs {
                        state.write_agg_result(wfuncno, NullableDatum::null());
                    }
                    if state.top_window {
                        state.status = WaStatus::PassThroughStrict;
                        continue;
                    }
                    state.status = WaStatus::PassThrough;
                } else {
                    state.status = WaStatus::Done;
                    return Ok(None);
                }
            }
            let qual_pass = {
                let WindowAggStateData {
                    ref mut qual,
                    ref mut scan_slot,
                    ..
                } = *state;
                exec_window_result_qual(qual.as_deref_mut(), estate, ecxt, result_id, scan_slot)?
            };
            if !qual_pass {
                // nodeWindowAgg.c:2467 InstrCountFiltered1(winstate, 1).
                estate.instr_count_filtered1(state.instr_idx);
                continue;
            }
            return Ok(Some(state.ps_ResultTupleSlot));
        } else if !state.top_window {
            return Ok(Some(state.ps_ResultTupleSlot));
        }
    }
}

/// `ExecEndWindowAgg` node-local half; the caller ends the outer child.
pub fn exec_end_window_agg(node: &mut WindowAggStateData<'_>) {
    if let Some(buffer) = node.buffer.take() {
        buffer.end();
    }
    node.part_eq = None;
    node.ord_eq = None;
    node.evaltrans = None;
    node.start_offset_state = None;
    node.end_offset_state = None;
    node.start_in_range = None;
    node.end_in_range = None;
    node.runcondition = None;
    node.qual = None;
    node.proj.release_frames();
    node.ps_ResultTupleDesc = None;
    for pf in node.perfunc.iter_mut() {
        pf.argstates.clear();
        pf.flinfo = None;
    }
    for pa in node.peragg.iter_mut() {
        pa.argstates.clear();
        pa.filterstate = None;
        pa.finalfn = None;
        match &mut pa.kernel {
            AggKernel::Generic { transfn } => transfn.fn_extra = None,
            AggKernel::MovingByVal {
                transfn,
                invtransfn,
            } => {
                transfn.fn_extra = None;
                invtransfn.fn_extra = None;
            }
            AggKernel::MovingIntSum { .. } => {}
        }
    }
    for df in node.default_final.iter_mut() {
        df.finalfn = None;
    }
    for slot in [
        &mut node.scan_slot,
        &mut node.first_part_slot,
        &mut node.agg_row_slot,
        &mut node.temp_slot_1,
        &mut node.temp_slot_2,
        &mut node.framehead_slot,
        &mut node.frametail_slot,
    ] {
        slot.base_mut().tts_tupleDescriptor = None;
    }
}

/// show_windowagg_info's tuplestore read; None before the buffer exists.
pub fn storage_stats(
    node: &mut WindowAggStateData<'_>,
) -> Option<types_core::instrument::TuplestoreInstrumentation> {
    node.buffer.as_mut().map(Tuplestore::get_stats)
}

/// `ExecReScanWindowAgg`; the caller (execami) rescans the outer child.
pub fn exec_rescan_window_agg<'mcx>(
    node: &mut WindowAggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
) {
    node.status = WaStatus::Run;
    node.all_first = true;
    node.release_partition(estate);
    let mcx = estate.es_query_cxt;
    exectuples::exec_clear_tuple(&mut node.first_part_slot, node.first_part_mcx);
    node.first_part_valid = false;
    exectuples::exec_clear_tuple(&mut node.temp_slot_1, mcx);
    exectuples::exec_clear_tuple(&mut node.temp_slot_2, mcx);
    exectuples::exec_clear_tuple(&mut node.framehead_slot, mcx);
    exectuples::exec_clear_tuple(&mut node.frametail_slot, mcx);
    let numfuncs = node.perfunc.len();
    let ecxt = estate.ecxt_mut(node.ps_ExprContext);
    for i in 0..numfuncs {
        ecxt.ecxt_aggvalues[i] = Datum::null();
        ecxt.ecxt_aggnulls[i] = false;
    }
}
