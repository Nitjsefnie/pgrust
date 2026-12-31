//! The built-in window functions (windowfuncs.c).

use super::*;

impl<'mcx> WindowAggStateData<'mcx> {
    pub(super) fn eval_windowfunction<F>(
        &mut self,
        estate: &mut EStateData<'mcx>,
        fetch: &mut F,
        perfunc_ix: usize,
    ) -> PgResult<()>
    where
        F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
    {
        let result: NullableDatum = match self.perfunc[perfunc_ix].kind {
            WfKind::RowNumber => {
                let curpos = self.currentpos;
                self.set_mark_position(perfunc_ix, curpos)?;
                NullableDatum::value(Datum::from_i64(curpos + 1))
            }
            WfKind::Rank => {
                let up = self.rank_up(estate, fetch, perfunc_ix)?;
                if up {
                    self.perfunc[perfunc_ix].rank = self.currentpos + 1;
                }
                NullableDatum::value(Datum::from_i64(self.perfunc[perfunc_ix].rank))
            }
            WfKind::DenseRank => {
                let up = self.rank_up(estate, fetch, perfunc_ix)?;
                if up {
                    self.perfunc[perfunc_ix].rank += 1;
                }
                NullableDatum::value(Datum::from_i64(self.perfunc[perfunc_ix].rank))
            }
            WfKind::PercentRank => {
                self.spool_tuples(estate, fetch, -1)?;
                let totalrows = self.spooled_rows;
                debug_assert!(totalrows > 0);
                let up = self.rank_up(estate, fetch, perfunc_ix)?;
                if up {
                    self.perfunc[perfunc_ix].rank = self.currentpos + 1;
                }
                if totalrows <= 1 {
                    NullableDatum::value(Datum::from_f64(0.0))
                } else {
                    let rank = self.perfunc[perfunc_ix].rank;
                    NullableDatum::value(Datum::from_f64(
                        (rank - 1) as f64 / (totalrows - 1) as f64,
                    ))
                }
            }
            WfKind::CumeDist => {
                self.spool_tuples(estate, fetch, -1)?;
                let totalrows = self.spooled_rows;
                debug_assert!(totalrows > 0);
                let up = self.rank_up(estate, fetch, perfunc_ix)?;
                if up || self.perfunc[perfunc_ix].rank == 1 {
                    self.perfunc[perfunc_ix].rank = self.currentpos + 1;
                    let mut row = self.perfunc[perfunc_ix].rank;
                    while row < totalrows {
                        if !self.rows_are_peers(estate, fetch, perfunc_ix, row - 1, row)? {
                            break;
                        }
                        self.perfunc[perfunc_ix].rank += 1;
                        row += 1;
                    }
                }
                let rank = self.perfunc[perfunc_ix].rank;
                NullableDatum::value(Datum::from_f64(rank as f64 / totalrows as f64))
            }
            WfKind::Ntile => {
                if self.perfunc[perfunc_ix].ntile == 0 {
                    self.spool_tuples(estate, fetch, -1)?;
                    let total = self.spooled_rows;
                    let nd = self.win_get_func_arg_current(estate, perfunc_ix, 0)?;
                    if nd.isnull {
                        self.write_result(perfunc_ix, NullableDatum::null());
                        return Ok(());
                    }
                    let nbuckets = nd.value.as_i32();
                    if nbuckets <= 0 {
                        return Err(ntile_arg_error());
                    }
                    let pf = &mut self.perfunc[perfunc_ix];
                    pf.ntile = 1;
                    pf.rows_per_bucket = 0;
                    pf.boundary = total / nbuckets as i64;
                    if pf.boundary <= 0 {
                        pf.boundary = 1;
                    } else {
                        pf.remainder = total % nbuckets as i64;
                        if pf.remainder != 0 {
                            pf.boundary += 1;
                        }
                    }
                }
                let pf = &mut self.perfunc[perfunc_ix];
                pf.rows_per_bucket += 1;
                if pf.boundary < pf.rows_per_bucket {
                    if pf.remainder != 0 && pf.ntile as i64 == pf.remainder {
                        pf.remainder = 0;
                        pf.boundary -= 1;
                    }
                    pf.ntile += 1;
                    pf.rows_per_bucket = 1;
                }
                NullableDatum::value(Datum::from_i32(pf.ntile))
            }
            WfKind::LeadLag {
                forward,
                withoffset,
                withdefault,
            } => {
                let (offset, const_offset) = if withoffset {
                    let nd = self.win_get_func_arg_current(estate, perfunc_ix, 1)?;
                    if nd.isnull {
                        self.write_result(perfunc_ix, NullableDatum::null());
                        return Ok(());
                    }
                    (nd.value.as_i32(), self.perfunc[perfunc_ix].arg1_stable)
                } else {
                    (1, true)
                };
                let relpos = leadlag_relpos(offset, forward);
                let (mut nd, isout) = self.win_get_func_arg_in_partition(
                    estate,
                    fetch,
                    perfunc_ix,
                    0,
                    relpos,
                    SeekType::Current,
                    const_offset,
                )?;
                if isout && withdefault {
                    nd = self.win_get_func_arg_current(estate, perfunc_ix, 2)?;
                }
                nd
            }
            WfKind::FirstValue => {
                let (nd, _isout) = self.win_get_func_arg_in_frame(
                    estate,
                    fetch,
                    perfunc_ix,
                    0,
                    0,
                    SeekType::Head,
                    true,
                )?;
                nd
            }
            WfKind::LastValue => {
                let (nd, _isout) = self.win_get_func_arg_in_frame(
                    estate,
                    fetch,
                    perfunc_ix,
                    0,
                    0,
                    SeekType::Tail,
                    true,
                )?;
                nd
            }
            WfKind::NthValue => {
                let nd = self.win_get_func_arg_current(estate, perfunc_ix, 1)?;
                if nd.isnull {
                    self.write_result(perfunc_ix, NullableDatum::null());
                    return Ok(());
                }
                let nth = nd.value.as_i32();
                let const_offset = self.perfunc[perfunc_ix].arg1_stable;
                if nth <= 0 {
                    return Err(nth_value_arg_error());
                }
                let (nd, _isout) = self.win_get_func_arg_in_frame(
                    estate,
                    fetch,
                    perfunc_ix,
                    0,
                    (nth - 1) as i64,
                    SeekType::Head,
                    const_offset,
                )?;
                nd
            }
            WfKind::Generic { collation } => {
                // eval_windowfunction (nodeWindowAgg.c:1034): the function
                // sees numArguments NULL argument slots (the real arguments
                // travel through the WindowObject, which only C-language
                // window functions consume); the result is minted in the
                // per-tuple result context, so C's WindowObject temp-slot
                // datumCopy has nothing to protect here.
                let per_tuple = estate.ecxt(self.ps_ExprContext).per_tuple_mcx();
                let pf = &mut self.perfunc[perfunc_ix];
                let flinfo = pf
                    .flinfo
                    .as_mut()
                    .expect("generic window function carries its FmgrInfo");
                let mut fcinfo = LocalFcinfo::<{ ::types_core::FUNC_MAX_ARGS }>::fresh(collation);
                fcinfo.nargs = pf.argstates.len() as i16;
                // SAFETY: the per-tuple context outlives this call.
                unsafe { fcinfo.set_result_mcx(per_tuple) };
                let v = flinfo.invoke(&mut fcinfo)?;
                NullableDatum {
                    value: v,
                    isnull: fcinfo.isnull,
                }
            }
            WfKind::PlainAgg { .. } => unreachable!("plain aggs go through eval_windowaggregates"),
        };
        let pf = &self.perfunc[perfunc_ix];
        let result = if !pf.resulttype_byval && !result.isnull && self.perfunc.len() > 1 {
            let mcx = estate.ecxt(self.ps_ExprContext).per_tuple_mcx();
            NullableDatum::value(datum_copy(mcx, result.value, pf.resulttype_len)?)
        } else {
            result
        };
        self.write_result(perfunc_ix, result);
        Ok(())
    }

    pub(super) fn write_result(&mut self, perfunc_ix: usize, result: NullableDatum) {
        let wfuncno = self.perfunc[perfunc_ix].wfuncno as usize;
        self.write_agg_result(wfuncno, result);
    }
}
