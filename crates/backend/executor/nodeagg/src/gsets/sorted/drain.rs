//! One group's rows folded, up to the first row of the next (nodeAgg.c, agg_retrieve_direct).

use super::*;

pub(crate) fn copy_into_first<'mcx>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
    fetched: Fetched,
) -> PgResult<()> {
    let mcx = estate.es_query_cxt;
    match fetched {
        Fetched::Outer(id) => {
            let slot = estate.slot_mut(id);
            let gs = node.gsets.as_mut().unwrap();
            let slot_mcx = gs.slot_mcx;
            exectuples::exec_copy_slot(&mut gs.first_slot, slot, slot_mcx, mcx)?;
        }
        Fetched::Sorted => {
            let gs = node.gsets.as_mut().unwrap();
            let GroupingSetsState {
                first_slot,
                sort_slot,
                slot_mcx,
                ..
            } = &mut **gs;
            exectuples::exec_copy_slot(first_slot, sort_slot, *slot_mcx, mcx)?;
        }
    }
    node.gsets.as_mut().unwrap().first_stored = true;
    Ok(())
}

// The inner advance loop: accumulate the group starting at first_slot until
// the outer input ends or the full-width grouping columns change.
pub(crate) fn drain_group<'mcx, F>(
    node: &mut AggStateData<'mcx>,
    estate: &mut EStateData<'mcx>,
    fetch_outer: &mut F,
) -> PgResult<()>
where
    F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
{
    let mcx = estate.es_query_cxt;
    let tmpcontext = node.tmpcontext;
    {
        let AggStateData {
            gsets,
            trans_init,
            trans_typ,
            agg_node,
            ..
        } = node;
        let gs = &mut **gsets.as_mut().unwrap();
        let GroupingSetsState {
            phases,
            first_slot,
            current_phase,
            hash,
            mixed,
            ..
        } = gs;
        // C: phase 1 (and only phase 1) of a mixed agg updates the hash
        // tables in the same advance.
        if *mixed && *current_phase == 0 {
            let h = hash.as_mut().expect("mixed grouping sets");
            lookup_hash_entries_slot(h, trans_init, trans_typ, *agg_node, first_slot, mcx)?;
        }
        if crate::trans_needs_driver(&phases[*current_phase].evaltrans) {
            ::executils::exec_eval_expr_with_subplans_outer(
                &mut phases[*current_phase].evaltrans,
                first_slot,
                estate,
                tmpcontext,
            )?;
        } else {
            let mut slots = EvalSlots {
                scan: None,
                inner: None,
                outer: Some(first_slot),
            };
            exec_eval_expr(&mut phases[*current_phase].evaltrans, &mut slots)?;
        }
    }
    if !node.pertrans_sort.is_empty() {
        let gs = node.gsets.as_ref().unwrap();
        let nsets = gs.phases[gs.current_phase].numsets.max(1);
        crate::collect_ordered_input(node, estate, nsets)?;
    }
    estate.reset_expr_context(node.tmpcontext);
    loop {
        let fetched = match fetch_input_tuple(node.gsets.as_mut().unwrap(), estate, fetch_outer)? {
            Some(f) => f,
            None => {
                let finish_spills = {
                    let gs = node.gsets.as_ref().unwrap();
                    gs.mixed && gs.current_phase == 0
                };
                // C agg_retrieve_direct (nodeAgg.c:2551): outer plan
                // exhausted during the hashing phase of a mixed agg — the
                // per-set initial spills must become batches HERE, or every
                // spilled tuple is silently dropped.
                if finish_spills {
                    hashagg_finish_initial_spills_gs(node, estate)?;
                }
                node.gsets.as_mut().unwrap().input_done = true;
                return Ok(());
            }
        };
        let crossed = {
            let gs = node.gsets.as_mut().unwrap();
            let phase = &gs.phases[gs.current_phase];
            if phase.aggstrategy != AGG_PLAIN && phase.num_cols > 0 {
                let num_cols = phase.num_cols;
                match fetched {
                    Fetched::Outer(id) => {
                        let outer_slot = estate.slot_mut(id);
                        let GroupingSetsState {
                            phases,
                            first_slot,
                            current_phase,
                            ..
                        } = &mut **gs;
                        let eq = phases[*current_phase].eqfunctions[num_cols - 1]
                            .as_mut()
                            .expect("full-width eqfunction built");
                        let mut slots = EvalSlots {
                            scan: None,
                            inner: Some(first_slot),
                            outer: Some(&mut *outer_slot),
                        };
                        if !exec_qual(Some(eq), &mut slots)? {
                            let GroupingSetsState {
                                pending_slot,
                                slot_mcx,
                                ..
                            } = &mut **gs;
                            exectuples::exec_copy_slot(pending_slot, outer_slot, *slot_mcx, mcx)?;
                            gs.have_pending = true;
                            return Ok(());
                        }
                        false
                    }
                    Fetched::Sorted => {
                        let GroupingSetsState {
                            phases,
                            first_slot,
                            pending_slot,
                            sort_slot,
                            slot_mcx,
                            current_phase,
                            ..
                        } = &mut **gs;
                        let eq = phases[*current_phase].eqfunctions[num_cols - 1]
                            .as_mut()
                            .expect("full-width eqfunction built");
                        let mut slots = EvalSlots {
                            scan: None,
                            inner: Some(first_slot),
                            outer: Some(&mut *sort_slot),
                        };
                        if !exec_qual(Some(eq), &mut slots)? {
                            exectuples::exec_copy_slot(pending_slot, sort_slot, *slot_mcx, mcx)?;
                            gs.have_pending = true;
                            return Ok(());
                        }
                        false
                    }
                }
            } else {
                false
            }
        };
        debug_assert!(!crossed);
        {
            let tmpcontext = node.tmpcontext;
            let AggStateData {
                gsets,
                trans_init,
                trans_typ,
                agg_node,
                ..
            } = node;
            let gs = &mut **gsets.as_mut().unwrap();
            match fetched {
                Fetched::Outer(id) => {
                    let GroupingSetsState {
                        phases,
                        current_phase,
                        hash,
                        mixed,
                        ..
                    } = gs;
                    if *mixed && *current_phase == 0 {
                        let h = hash.as_mut().expect("mixed grouping sets");
                        lookup_hash_entries_id(
                            h, trans_init, trans_typ, *agg_node, id, estate, mcx,
                        )?;
                    }
                    if crate::trans_needs_driver(&phases[*current_phase].evaltrans) {
                        estate.ecxt_mut(tmpcontext).ecxt_outertuple = Some(id);
                        ::executils::exec_eval_expr_with_subplans(
                            &mut phases[*current_phase].evaltrans,
                            estate,
                            tmpcontext,
                        )?;
                    } else {
                        let outer_slot = estate.slot_mut(id);
                        let mut slots = EvalSlots {
                            scan: None,
                            inner: None,
                            outer: Some(outer_slot),
                        };
                        exec_eval_expr(&mut phases[*current_phase].evaltrans, &mut slots)?;
                    }
                }
                Fetched::Sorted => {
                    let GroupingSetsState {
                        phases,
                        sort_slot,
                        current_phase,
                        mixed,
                        ..
                    } = gs;
                    debug_assert!(!*mixed || *current_phase > 0);
                    if crate::trans_needs_driver(&phases[*current_phase].evaltrans) {
                        ::executils::exec_eval_expr_with_subplans_outer(
                            &mut phases[*current_phase].evaltrans,
                            sort_slot,
                            estate,
                            tmpcontext,
                        )?;
                    } else {
                        let mut slots = EvalSlots {
                            scan: None,
                            inner: None,
                            outer: Some(sort_slot),
                        };
                        exec_eval_expr(&mut phases[*current_phase].evaltrans, &mut slots)?;
                    }
                }
            }
        }
        if !node.pertrans_sort.is_empty() {
            let gs = node.gsets.as_ref().unwrap();
            let nsets = gs.phases[gs.current_phase].numsets.max(1);
            crate::collect_ordered_input(node, estate, nsets)?;
        }
        estate.reset_expr_context(node.tmpcontext);
    }
}
