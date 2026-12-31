//! Aggregates over the default frame, which only grows (nodeWindowAgg.c, eval_windowaggregates).

use super::*;

impl<'mcx> WindowAggStateData<'mcx> {
    pub(super) fn write_agg_result(&mut self, wfuncno: usize, result: NullableDatum) {
        // SAFETY: wfuncno < numfuncs elements of the once-allocated arrays.
        unsafe {
            self.agg_values_base
                .as_ptr()
                .add(wfuncno)
                .write(result.value);
            self.agg_nulls_base
                .as_ptr()
                .add(wfuncno)
                .write(result.isnull);
        }
    }

    pub(super) fn eval_windowaggregates_default<F>(
        &mut self,
        estate: &mut EStateData<'mcx>,
        fetch: &mut F,
    ) -> PgResult<()>
    where
        F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
    {
        if self.aggregatedupto > self.currentpos {
            for aggno in 0..self.numaggs {
                let wfuncno = self.peragg_wfuncno[aggno] as usize;
                let saved = self.agg_saved[aggno];
                self.write_agg_result(wfuncno, saved);
            }
            return Ok(());
        }

        if self.currentpos == 0 {
            self.default_agg_partition_init()?;
        }

        loop {
            if !self.agg_row_valid {
                if !self.gettupleslot_at(
                    estate,
                    fetch,
                    None,
                    self.aggregatedupto,
                    WhichSlot::AggRow,
                )? {
                    break;
                }
                self.agg_row_valid = true;
            }
            if self.aggregatedupto > self.currentpos {
                let Self {
                    ref mut agg_row_slot,
                    ref mut scan_slot,
                    ref mut ord_eq,
                    tmpcontext,
                    ..
                } = *self;
                if !Self::are_peers(
                    estate,
                    ord_eq.as_deref_mut(),
                    tmpcontext,
                    agg_row_slot,
                    scan_slot,
                )? {
                    break;
                }
            }
            {
                let Self {
                    ref mut evaltrans,
                    ref mut agg_row_slot,
                    tmpcontext,
                    ..
                } = *self;
                let et = evaltrans.as_mut().unwrap();
                if expr_needs_driver(et) {
                    ::executils::exec_eval_expr_with_subplans_outer(
                        et,
                        agg_row_slot,
                        estate,
                        tmpcontext,
                    )?;
                } else {
                    let mut slots = EvalSlots {
                        scan: None,
                        inner: None,
                        outer: Some(&mut *agg_row_slot),
                    };
                    exec_eval_expr(et, &mut slots)?;
                }
            }
            estate.reset_expr_context(self.tmpcontext);
            self.aggregatedupto += 1;
            self.agg_row_valid = false;
        }

        self.default_agg_finalize_save(estate)
    }

    pub(super) fn default_agg_partition_init(&mut self) -> PgResult<()> {
        let mut an = self.agg_node.expect("aggs imply agg_node");
        // SAFETY: sole access path to the node during the reset.
        unsafe { an.as_mut() }.reset();
        for aggno in 0..self.trans_init.len() {
            let init = self.trans_init[aggno];
            let value = if !init.isnull && !self.trans_byval[aggno] {
                // SAFETY: node-lifetime initval datum; agg_node is live.
                unsafe {
                    ::execexpr::agg_datum_copy(
                        an.as_ref().aggcontext(),
                        init.value,
                        self.trans_typlen[aggno],
                    )?
                }
            } else {
                init.value
            };
            // SAFETY: aggno < the pergroup array's once-allocated length.
            unsafe {
                self.pergroup_base.as_ptr().add(aggno).write(AggPerGroup {
                    trans_value: value,
                    trans_value_is_null: init.isnull,
                    no_trans_value: init.isnull,
                });
            }
        }
        Ok(())
    }

    pub(super) fn default_agg_finalize_save(
        &mut self,
        estate: &mut EStateData<'mcx>,
    ) -> PgResult<()> {
        let per_tuple = estate.ecxt(self.ps_ExprContext).per_tuple_mcx();
        let an = self.agg_node.expect("aggs imply agg_node");
        let agg_fm = Some(an.cast());
        let saved_mcx = self.clear_saved();
        for aggno in 0..self.numaggs {
            let wfuncno = self.peragg_wfuncno[aggno] as usize;
            // SAFETY: as the initialize loop above.
            let pg = unsafe { *self.pergroup_base.as_ptr().add(aggno) };
            let df = &mut self.default_final[aggno];
            let trans_value = if !pg.trans_value_is_null && df.trans_typlen == -1 {
                // SAFETY: a non-null by-ref transvalue points at a live image.
                unsafe {
                    datum::expandeddatum::make_expanded_object_read_only_internal(pg.trans_value)
                }
            } else {
                pg.trans_value
            };
            let result = match df.finalfn.as_mut() {
                None => NullableDatum {
                    value: trans_value,
                    isnull: pg.trans_value_is_null,
                },
                Some(flinfo) => call_window_finalfn(
                    flinfo,
                    df.num_final_args as usize,
                    df.agg_collation,
                    agg_fm,
                    per_tuple,
                    NullableDatum {
                        value: trans_value,
                        isnull: pg.trans_value_is_null,
                    },
                )?,
            };
            let saved = if !result.isnull && !df.resulttype_byval {
                // SAFETY: non-null by-ref finalfn result, live this call.
                NullableDatum {
                    value: unsafe {
                        ::execexpr::agg_datum_copy(saved_mcx, result.value, df.resulttype_len)?
                    },
                    isnull: false,
                }
            } else {
                result
            };
            self.agg_saved[aggno] = saved;
            self.write_agg_result(wfuncno, result);
        }
        Ok(())
    }

    /// The context of the saved results, emptied of the last row's.
    pub(super) fn clear_saved(&mut self) -> ::mcx::Mcx<'mcx> {
        // SAFETY: the node's own, which lives for 'mcx; the row that read them is over.
        unsafe {
            self.saved_results.as_mut().reset();
            self.saved_results.as_ref().aggcontext()
        }
    }
}
