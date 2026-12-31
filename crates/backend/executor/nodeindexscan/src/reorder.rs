//! Rows whose distance is checked again, put in order by a queue (nodeIndexscan.c, IndexNextWithReorder).

use super::*;

/// `cmp_orderbyvals` (nodeIndexscan.c): raw ssup comparator, NULLS LAST only
/// (match_pathkeys_to_index builds nothing else).
pub(super) fn cmp_orderbyvals(
    adist: &[Datum],
    anulls: &[bool],
    bdist: &[Datum],
    bnulls: &[bool],
    sort_support: &[SortSupport],
) -> i32 {
    for (i, ssup) in sort_support.iter().enumerate() {
        match (anulls[i], bnulls[i]) {
            (true, false) => return 1,
            (false, true) => return -1,
            (true, true) => return 0,
            (false, false) => {}
        }
        let result = apply_cmp(ssup.comparator, adist[i], bdist[i]);
        if result != 0 {
            return result;
        }
    }
    0
}

impl<'mcx> IndexScanState<'mcx> {
    /// `IndexNextWithReorder` (nodeIndexscan.c:169): tuples whose index-
    /// reported distance was inexact (or that arrived behind a smaller queued
    /// tuple) go through the pairing-heap reorder queue.
    pub(super) fn index_next_with_reorder(
        &mut self,
        estate: &mut EStateData<'mcx>,
    ) -> PgResult<bool> {
        let mcx = estate.es_query_cxt;
        debug_assert!(!matches!(
            self.iss_OrderDir,
            ScanDirection::BackwardScanDirection
        ));
        debug_assert!(matches!(
            estate.es_direction,
            ScanDirection::ForwardScanDirection
        ));

        if self.iss_ScanDesc.is_none() {
            self.open_scandesc(estate)?;
        }
        let slot_id = self.ss.ss_ScanTupleSlot;
        let ecxt = self.ss.ps_ExprContext;
        let plan_node_id = self.iss_PlanNodeId;
        let instr_idx = self.ss.instr_idx;
        let IndexScanState {
            iss_ScanDesc,
            iss_OrderBy,
            indexqualorig,
            ..
        } = self;
        // SAFETY: written by open_scandesc when None.
        let scandesc = unsafe { iss_ScanDesc.as_deref_mut().unwrap_unchecked() };
        let ob = iss_OrderBy
            .as_deref_mut()
            .expect("reorder path has ORDER BY state");

        loop {
            check_for_interrupts()?;

            if let Some(topmost) = ob.queue.first() {
                if ob.reached_end
                    || cmp_orderbyvals(
                        &topmost.orderbyvals,
                        &topmost.orderbynulls,
                        &scandesc.xs_orderbyvals,
                        &scandesc.xs_orderbynulls,
                        &ob.sort_support,
                    ) <= 0
                {
                    let rt = ob.queue.remove_first().expect("non-empty queue");
                    exectuples::exec_force_store_heap_tuple_owned(
                        rt.htup,
                        estate.slot_mut(slot_id),
                        mcx,
                    )?;
                    return Ok(true);
                }
            } else if ob.reached_end {
                exectuples::exec_clear_tuple(estate.slot_mut(slot_id), mcx);
                return Ok(false);
            }

            // next_indextuple: fetch, rechecking lossy index quals.
            let fetched = loop {
                if !index_getnext_slot(
                    mcx,
                    scandesc,
                    ScanDirection::ForwardScanDirection,
                    estate.slot_mut(slot_id),
                )? {
                    break false;
                }
                if estate.es_instrument != 0 {
                    let n = scandesc.xs_nsearches;
                    estate.instr_set_index_nsearches(plan_node_id, n);
                }
                if scandesc.xs_recheck {
                    let passes = exec_recheck_qual_and_reset(
                        indexqualorig.as_deref_mut(),
                        estate,
                        ecxt,
                        slot_id,
                    )?;
                    if !passes {
                        estate.instr_count_filtered2(instr_idx);
                        check_for_interrupts()?;
                        continue;
                    }
                }
                break true;
            };
            if !fetched {
                // Index exhausted; drain the queue.
                ob.reached_end = true;
                continue;
            }

            let (was_exact, use_node_vals) = if scandesc.xs_recheckorderby {
                estate.ecxt_mut(ecxt).ecxt_scantuple = Some(slot_id);
                estate.ecxt_mut(ecxt).reset();
                for (i, expr) in ob.orderbyorig.iter_mut().enumerate() {
                    // SAFETY: the per-tuple context object outlives the plan (reset-only).
                    unsafe { expr.arm_result_mcx_raw(estate.ecxt(ecxt).per_tuple_mcx()) };
                    let nd = if expr.has_subplan() {
                        ::executils::exec_eval_expr_with_subplans(expr, estate, ecxt)?
                    } else {
                        let mut slots = EvalSlots {
                            scan: Some(estate.slot_mut(slot_id)),
                            inner: None,
                            outer: None,
                        };
                        exec_eval_expr(expr, &mut slots)?
                    };
                    ob.values[i] = nd.value;
                    ob.nulls[i] = nd.isnull;
                }
                let cmp = cmp_orderbyvals(
                    &ob.values,
                    &ob.nulls,
                    &scandesc.xs_orderbyvals,
                    &scandesc.xs_orderbynulls,
                    &ob.sort_support,
                );
                if cmp < 0 {
                    return Err(Box::new(PgError::error(
                        "index returned tuples in wrong order",
                    )));
                }
                (cmp == 0, true)
            } else {
                (true, false)
            };

            let needs_queue = !was_exact || {
                match ob.queue.first() {
                    Some(topmost) => {
                        let (lv, ln): (&[Datum], &[bool]) = if use_node_vals {
                            (&ob.values, &ob.nulls)
                        } else {
                            (&scandesc.xs_orderbyvals, &scandesc.xs_orderbynulls)
                        };
                        cmp_orderbyvals(
                            lv,
                            ln,
                            &topmost.orderbyvals,
                            &topmost.orderbynulls,
                            &ob.sort_support,
                        ) > 0
                    }
                    None => false,
                }
            };
            if !needs_queue {
                return Ok(true);
            }

            let rt = {
                let htup =
                    exectuples::exec_copy_slot_heap_tuple(estate.slot_mut(slot_id), mcx, mcx)?;
                let (vals, nulls): (&[Datum], &[bool]) = if use_node_vals {
                    (&ob.values, &ob.nulls)
                } else {
                    (&scandesc.xs_orderbyvals, &scandesc.xs_orderbynulls)
                };
                let n = ob.sort_support.len();
                let mut orderbyvals: PgVec<'mcx, Datum> = PgVec::new_in(mcx);
                let mut orderbynulls: PgVec<'mcx, bool> = PgVec::new_in(mcx);
                for i in 0..n {
                    if nulls[i] {
                        orderbyvals.push(Datum::null());
                    } else {
                        orderbyvals.push(::adt_scalar::datum_copy(
                            mcx,
                            vals[i],
                            ob.typbyvals[i],
                            ob.typlens[i],
                        )?);
                    }
                    orderbynulls.push(nulls[i]);
                }
                ReorderTuple {
                    htup,
                    orderbyvals,
                    orderbynulls,
                }
            };
            ob.queue.add(rt);
        }
    }
}
