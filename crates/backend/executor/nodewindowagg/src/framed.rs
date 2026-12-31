//! Aggregates over a moving frame (nodeWindowAgg.c, eval_windowaggregates).

use super::*;

impl<'mcx> WindowAggStateData<'mcx> {
    pub(super) fn initialize_windowaggregate(&mut self, aggno: usize) -> PgResult<()> {
        let pa = &mut self.peragg[aggno];
        if pa.private_ctx {
            // SAFETY: sole access path to the per-agg node during the reset.
            unsafe { pa.agg_state.as_mut() }.reset();
        }
        // C datumCopy's a by-ref initval into the aggcontext: the transfns mutate the transvalue in
        // place (float8_accum's agg leg).
        let sentinel = matches!(pa.kernel, AggKernel::MovingIntSum { .. });
        pa.trans_value = if sentinel || pa.trans_byval || pa.init_value.isnull {
            pa.init_value
        } else {
            // SAFETY: shared read of the per-agg context handle.
            let ctx = unsafe { pa.agg_state.as_ref() }.aggcontext();
            NullableDatum {
                // SAFETY: non-null by-ref initval datum, live for the node.
                value: unsafe {
                    ::execexpr::agg_datum_copy(ctx, pa.init_value.value, pa.trans_typlen)?
                },
                isnull: false,
            }
        };
        pa.trans_count = 0;
        pa.int_sum = Int8TransState::default();
        pa.result_value = NullableDatum::null();
        Ok(())
    }

    pub(super) fn eval_agg_args(
        &mut self,
        estate: &mut EStateData<'mcx>,
        aggno: usize,
        which: WhichSlot,
        out: &mut [NullableDatum],
    ) -> PgResult<()> {
        let Self {
            ref mut peragg,
            ref mut agg_row_slot,
            ref mut temp_slot_1,
            ref mut temp_slot_2,
            tmpcontext,
            ..
        } = *self;
        let slot = match which {
            WhichSlot::AggRow => agg_row_slot,
            WhichSlot::Temp1 => temp_slot_1,
            WhichSlot::Temp2 => temp_slot_2,
        };
        let pa = &mut peragg[aggno];
        for (i, st) in pa.argstates.iter_mut().enumerate() {
            out[i] = if expr_needs_driver(st) {
                ::executils::exec_eval_expr_with_subplans_outer(st, slot, estate, tmpcontext)?
            } else {
                let mut slots = EvalSlots {
                    scan: None,
                    inner: None,
                    outer: Some(&mut *slot),
                };
                exec_eval_expr(st, &mut slots)?
            };
        }
        Ok(())
    }

    // The FILTER gate of advance_windowaggregate[_base]; true = advance.
    pub(super) fn agg_filter_passes(
        &mut self,
        estate: &mut EStateData<'mcx>,
        aggno: usize,
        which: WhichSlot,
    ) -> PgResult<bool> {
        let Self {
            ref mut peragg,
            ref mut agg_row_slot,
            ref mut temp_slot_1,
            ref mut temp_slot_2,
            tmpcontext,
            ..
        } = *self;
        let Some(f) = peragg[aggno].filterstate.as_mut() else {
            return Ok(true);
        };
        let slot = match which {
            WhichSlot::AggRow => agg_row_slot,
            WhichSlot::Temp1 => temp_slot_1,
            WhichSlot::Temp2 => temp_slot_2,
        };
        let res = if expr_needs_driver(f) {
            ::executils::exec_eval_expr_with_subplans_outer(f, slot, estate, tmpcontext)?
        } else {
            let mut slots = EvalSlots {
                scan: None,
                inner: None,
                outer: Some(&mut *slot),
            };
            exec_eval_expr(f, &mut slots)?
        };
        Ok(!res.isnull && res.value.as_bool())
    }

    // advance_windowaggregate (nodeWindowAgg.c).
    pub(super) fn advance_windowaggregate(
        &mut self,
        estate: &mut EStateData<'mcx>,
        aggno: usize,
        which: WhichSlot,
    ) -> PgResult<()> {
        if !self.agg_filter_passes(estate, aggno, which)? {
            return Ok(());
        }
        if (self.peragg[aggno].num_arguments as usize) < WIN_SMALL_FCINFO {
            self.advance_windowaggregate_n::<WIN_SMALL_FCINFO>(estate, aggno, which)
        } else {
            self.advance_windowaggregate_n::<{ ::types_core::FUNC_MAX_ARGS }>(estate, aggno, which)
        }
    }

    // The transition call proper over an N-slot frame (N > numArguments: args[0] is the
    // transvalue).
    pub(super) fn advance_windowaggregate_n<const N: usize>(
        &mut self,
        estate: &mut EStateData<'mcx>,
        aggno: usize,
        which: WhichSlot,
    ) -> PgResult<()> {
        let nargs = self.peragg[aggno].num_arguments as usize;
        debug_assert!(nargs < N);
        let mut args = [NullableDatum::null(); N];
        self.eval_agg_args(estate, aggno, which, &mut args[..nargs])?;
        let pa = &mut self.peragg[aggno];

        if pa.fn_strict {
            for a in &args[..nargs] {
                if a.isnull {
                    return Ok(());
                }
            }
            if pa.trans_count == 0 && pa.trans_value.isnull {
                // C's ExecAggInitGroup shape: the first input becomes the
                // transvalue, datumCopy'd into the aggcontext when by-ref.
                pa.trans_value = if !args[0].isnull && !pa.trans_byval {
                    // SAFETY: shared read of the per-agg context handle.
                    let ctx = unsafe { pa.agg_state.as_ref() }.aggcontext();
                    NullableDatum {
                        // SAFETY: non-null by-ref arg datum, live this call.
                        value: unsafe {
                            ::execexpr::agg_datum_copy(ctx, args[0].value, pa.trans_typlen)?
                        },
                        isnull: false,
                    }
                } else {
                    args[0]
                };
                pa.trans_count = 1;
                return Ok(());
            }
            if pa.trans_value.isnull {
                debug_assert!(!pa.has_inverse);
                return Ok(());
            }
        }

        match &mut pa.kernel {
            AggKernel::MovingIntSum { int2 } => {
                let v = if *int2 {
                    args[0].value.as_i16() as i64
                } else {
                    args[0].value.as_i32() as i64
                };
                pa.int_sum.count += 1;
                pa.int_sum.sum += v;
                pa.trans_count += 1;
            }
            AggKernel::Generic { transfn } | AggKernel::MovingByVal { transfn, .. } => {
                let mut fcinfo = LocalFcinfo::<N>::fresh(pa.win_collation);
                fcinfo.nargs = (nargs + 1) as i16;
                fcinfo.context = Some(pa.agg_state.cast());
                // SAFETY: the per-tuple context outlives this call.
                unsafe { fcinfo.set_result_mcx(estate.ecxt(self.tmpcontext).per_tuple_mcx()) };
                fcinfo.args[0] = pa.trans_value;
                fcinfo.args[1..=nargs].copy_from_slice(&args[..nargs]);
                let mut newval = transfn.invoke(&mut fcinfo)?;
                if fcinfo.isnull && pa.has_inverse {
                    return Err(moving_transfn_returned_null());
                }
                if !pa.trans_byval
                    && !fcinfo.isnull
                    && newval.as_usize() != pa.trans_value.value.as_usize()
                {
                    // SAFETY: shared read of the per-agg context handle.
                    let ctx = unsafe { pa.agg_state.as_ref() }.aggcontext();
                    // SAFETY: non-null by-ref transfn result, live this call.
                    newval = unsafe { ::execexpr::agg_datum_copy(ctx, newval, pa.trans_typlen)? };
                }
                pa.trans_count += 1;
                pa.trans_value = NullableDatum {
                    value: newval,
                    isnull: fcinfo.isnull,
                };
            }
        }
        Ok(())
    }

    // advance_windowaggregate_base: remove the oldest row via the inverse transition.
    pub(super) fn advance_windowaggregate_base(
        &mut self,
        estate: &mut EStateData<'mcx>,
        aggno: usize,
    ) -> PgResult<bool> {
        if !self.agg_filter_passes(estate, aggno, WhichSlot::Temp1)? {
            return Ok(true);
        }
        if (self.peragg[aggno].num_arguments as usize) < WIN_SMALL_FCINFO {
            self.advance_windowaggregate_base_n::<WIN_SMALL_FCINFO>(estate, aggno)
        } else {
            self.advance_windowaggregate_base_n::<{ ::types_core::FUNC_MAX_ARGS }>(estate, aggno)
        }
    }

    // The inverse-transition call proper over an N-slot frame (as advance_windowaggregate_n).
    pub(super) fn advance_windowaggregate_base_n<const N: usize>(
        &mut self,
        estate: &mut EStateData<'mcx>,
        aggno: usize,
    ) -> PgResult<bool> {
        let nargs = self.peragg[aggno].num_arguments as usize;
        debug_assert!(nargs < N);
        let mut args = [NullableDatum::null(); N];
        self.eval_agg_args(estate, aggno, WhichSlot::Temp1, &mut args[..nargs])?;

        if self.peragg[aggno].fn_strict {
            for a in &args[..nargs] {
                if a.isnull {
                    return Ok(true);
                }
            }
        }
        debug_assert!(self.peragg[aggno].trans_count > 0);
        if self.peragg[aggno].trans_value.isnull {
            return Err(internal(
                "aggregate transition value is NULL before inverse transition",
            ));
        }
        if self.peragg[aggno].trans_count == 1 {
            self.initialize_windowaggregate(aggno)?;
            return Ok(true);
        }

        let pa = &mut self.peragg[aggno];
        match &mut pa.kernel {
            AggKernel::MovingIntSum { int2 } => {
                let v = if *int2 {
                    args[0].value.as_i16() as i64
                } else {
                    args[0].value.as_i32() as i64
                };
                pa.int_sum.count -= 1;
                pa.int_sum.sum -= v;
                pa.trans_count -= 1;
            }
            AggKernel::MovingByVal { invtransfn, .. } => {
                let mut fcinfo = LocalFcinfo::<N>::fresh(pa.win_collation);
                fcinfo.nargs = (nargs + 1) as i16;
                fcinfo.context = Some(pa.agg_state.cast());
                // SAFETY: the per-tuple context outlives this call.
                unsafe { fcinfo.set_result_mcx(estate.ecxt(self.tmpcontext).per_tuple_mcx()) };
                fcinfo.args[0] = pa.trans_value;
                fcinfo.args[1..=nargs].copy_from_slice(&args[..nargs]);
                let mut newval = invtransfn.invoke(&mut fcinfo)?;
                if fcinfo.isnull {
                    return Ok(false);
                }
                if !pa.trans_byval && newval.as_usize() != pa.trans_value.value.as_usize() {
                    // SAFETY: shared read of the per-agg context handle.
                    let ctx = unsafe { pa.agg_state.as_ref() }.aggcontext();
                    // SAFETY: non-null by-ref invtransfn result, live this call.
                    newval = unsafe { ::execexpr::agg_datum_copy(ctx, newval, pa.trans_typlen)? };
                }
                pa.trans_count -= 1;
                pa.trans_value = NullableDatum {
                    value: newval,
                    isnull: false,
                };
            }
            AggKernel::Generic { .. } => unreachable!("no inverse transition"),
        }
        Ok(true)
    }

    // finalize_windowaggregate: int2int4_sum kernel, fmgr finalfn, or the bare transValue. finalfn
    // results land in per-tuple memory (nodeAgg precedent).
    pub(super) fn finalize_windowaggregate(
        &mut self,
        estate: &EStateData<'mcx>,
        aggno: usize,
    ) -> PgResult<NullableDatum> {
        let per_tuple = estate.ecxt(self.ps_ExprContext).per_tuple_mcx();
        let pa = &mut self.peragg[aggno];
        Ok(match &pa.kernel {
            AggKernel::MovingIntSum { .. } => {
                if pa.int_sum.count == 0 {
                    NullableDatum::null()
                } else {
                    NullableDatum::value(Datum::from_i64(pa.int_sum.sum))
                }
            }
            _ => {
                let trans_value = if !pa.trans_value.isnull && pa.trans_typlen == -1 {
                    // SAFETY: a non-null by-ref transvalue points at a live
                    // image (C MakeExpandedObjectReadOnly).
                    unsafe {
                        datum::expandeddatum::make_expanded_object_read_only_internal(
                            pa.trans_value.value,
                        )
                    }
                } else {
                    pa.trans_value.value
                };
                match pa.finalfn.as_mut() {
                    None => NullableDatum {
                        value: trans_value,
                        isnull: pa.trans_value.isnull,
                    },
                    Some(flinfo) => call_window_finalfn(
                        flinfo,
                        pa.num_final_args as usize,
                        pa.win_collation,
                        Some(pa.agg_state.cast()),
                        per_tuple,
                        NullableDatum {
                            value: trans_value,
                            isnull: pa.trans_value.isnull,
                        },
                    )?,
                }
            }
        })
    }

    pub(super) fn eval_windowaggregates_framed<F>(
        &mut self,
        estate: &mut EStateData<'mcx>,
        fetch: &mut F,
    ) -> PgResult<()>
    where
        F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
    {
        let numaggs = self.numaggs;
        let fo = self.frameOptions;

        self.update_frameheadpos(estate, fetch)?;
        if self.frameheadpos < self.aggregatedbase {
            return Err(internal("window frame head moved backward"));
        }

        if self.aggregatedbase == self.frameheadpos
            && fo & (FRAMEOPTION_END_UNBOUNDED_FOLLOWING | FRAMEOPTION_END_CURRENT_ROW) != 0
            && fo & FRAMEOPTION_EXCLUSION == 0
            && self.aggregatedbase <= self.currentpos
            && self.aggregatedupto > self.currentpos
        {
            for aggno in 0..numaggs {
                let wfuncno = self.peragg[aggno].wfuncno as usize;
                let saved = self.peragg[aggno].result_value;
                self.write_agg_result(wfuncno, saved);
            }
            return Ok(());
        }

        let mut numaggs_restart = 0;
        for aggno in 0..numaggs {
            let restart = self.currentpos == 0
                || (self.aggregatedbase != self.frameheadpos && !self.peragg[aggno].has_inverse)
                || fo & FRAMEOPTION_EXCLUSION != 0
                || self.aggregatedupto <= self.frameheadpos;
            self.peragg[aggno].restart = restart;
            if restart {
                numaggs_restart += 1;
            }
        }

        while numaggs_restart < numaggs && self.aggregatedbase < self.frameheadpos {
            if !self.gettupleslot_at(estate, fetch, None, self.aggregatedbase, WhichSlot::Temp1)? {
                return Err(internal("could not re-fetch previously fetched frame row"));
            }
            for aggno in 0..numaggs {
                if self.peragg[aggno].restart {
                    continue;
                }
                if !self.advance_windowaggregate_base(estate, aggno)? {
                    self.peragg[aggno].restart = true;
                    numaggs_restart += 1;
                }
            }
            estate.reset_expr_context(self.tmpcontext);
            self.aggregatedbase += 1;
            let mcx = estate.es_query_cxt;
            exectuples::exec_clear_tuple(&mut self.temp_slot_1, mcx);
        }

        self.aggregatedbase = self.frameheadpos;
        if self.agg_mark_active && self.buffer.is_some() {
            self.set_agg_mark_position(self.frameheadpos)?;
        }

        // C resets the shared aggcontext when anything restarts (shared-ctx aggregates provably
        // restart together).
        if numaggs_restart > 0 {
            let mut an = self.agg_node.expect("aggs imply agg_node");
            // SAFETY: sole access path to the node during the reset.
            unsafe { an.as_mut() }.reset();
        }
        for aggno in 0..numaggs {
            if self.peragg[aggno].restart {
                self.initialize_windowaggregate(aggno)?;
            } else if !self.peragg[aggno].result_value.isnull {
                self.peragg[aggno].result_value = NullableDatum::null();
            }
        }

        let aggregatedupto_nonrestarted = self.aggregatedupto;
        if numaggs_restart > 0 && self.aggregatedupto != self.frameheadpos {
            self.aggregatedupto = self.frameheadpos;
            self.agg_row_valid = false;
            let mcx = estate.es_query_cxt;
            exectuples::exec_clear_tuple(&mut self.agg_row_slot, mcx);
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
            let ret =
                self.row_is_in_frame(estate, fetch, self.aggregatedupto, WhichSlot::AggRow)?;
            if ret < 0 {
                break;
            }
            if ret > 0 {
                for aggno in 0..numaggs {
                    if !self.peragg[aggno].restart
                        && self.aggregatedupto < aggregatedupto_nonrestarted
                    {
                        continue;
                    }
                    self.advance_windowaggregate(estate, aggno, WhichSlot::AggRow)?;
                }
            }
            estate.reset_expr_context(self.tmpcontext);
            self.aggregatedupto += 1;
            self.agg_row_valid = false;
        }
        debug_assert!(aggregatedupto_nonrestarted <= self.aggregatedupto);

        for aggno in 0..numaggs {
            let result = self.finalize_windowaggregate(estate, aggno)?;
            let pa = &self.peragg[aggno];
            let saved = if !result.isnull && !pa.resulttype_byval {
                // SAFETY: shared read of the per-agg context handle.
                let ctx = unsafe { pa.agg_state.as_ref() }.aggcontext();
                NullableDatum {
                    // SAFETY: non-null by-ref finalfn result, live this call.
                    value: unsafe {
                        ::execexpr::agg_datum_copy(ctx, result.value, pa.resulttype_len)?
                    },
                    isnull: false,
                }
            } else {
                result
            };
            self.peragg[aggno].result_value = saved;
            let wfuncno = self.peragg[aggno].wfuncno as usize;
            self.write_agg_result(wfuncno, result);
        }
        Ok(())
    }
}
