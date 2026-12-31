//! Which rows the frame holds, and a function's arguments on one of them (nodeWindowAgg.c).

use super::*;

impl<'mcx> WindowAggStateData<'mcx> {
    // row_is_in_frame (nodeWindowAgg.c): -1 out of frame and none follow,
    // 0 out of frame, 1 in frame.
    pub(super) fn row_is_in_frame<F>(
        &mut self,
        estate: &mut EStateData<'mcx>,
        fetch: &mut F,
        pos: i64,
        which_slot: WhichSlot,
    ) -> PgResult<i32>
    where
        F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
    {
        let fo = self.frameOptions;
        debug_assert!(pos >= 0);
        self.update_frameheadpos(estate, fetch)?;
        if pos < self.frameheadpos {
            return Ok(0);
        }
        if fo & FRAMEOPTION_END_CURRENT_ROW != 0 {
            if fo & FRAMEOPTION_ROWS != 0 {
                if pos > self.currentpos {
                    return Ok(-1);
                }
            } else {
                debug_assert!(fo & (FRAMEOPTION_RANGE | FRAMEOPTION_GROUPS) != 0);
                if pos > self.currentpos {
                    let peers = {
                        let Self {
                            ref mut agg_row_slot,
                            ref mut temp_slot_1,
                            ref mut temp_slot_2,
                            ref mut scan_slot,
                            ref mut ord_eq,
                            tmpcontext,
                            ..
                        } = *self;
                        let slot = match which_slot {
                            WhichSlot::AggRow => agg_row_slot,
                            WhichSlot::Temp1 => temp_slot_1,
                            WhichSlot::Temp2 => temp_slot_2,
                        };
                        Self::are_peers(estate, ord_eq.as_deref_mut(), tmpcontext, slot, scan_slot)?
                    };
                    if !peers {
                        return Ok(-1);
                    }
                }
            }
        } else if fo & FRAMEOPTION_END_OFFSET != 0 {
            if fo & FRAMEOPTION_ROWS != 0 {
                let mut offset = self.end_offset_value.as_i64();
                if fo & FRAMEOPTION_END_OFFSET_PRECEDING != 0 {
                    offset = -offset;
                }
                // On overflow the frame end is beyond i64 range: the frame
                // extends to end of partition, so the row is in frame.
                if self
                    .currentpos
                    .checked_add(offset)
                    .is_some_and(|end| pos > end)
                {
                    return Ok(-1);
                }
            } else {
                debug_assert!(fo & (FRAMEOPTION_RANGE | FRAMEOPTION_GROUPS) != 0);
                self.update_frametailpos(estate, fetch)?;
                if pos >= self.frametailpos {
                    return Ok(-1);
                }
            }
        }
        if fo & FRAMEOPTION_EXCLUDE_CURRENT_ROW != 0 {
            if pos == self.currentpos {
                return Ok(0);
            }
        } else if fo & FRAMEOPTION_EXCLUDE_GROUP != 0
            || (fo & FRAMEOPTION_EXCLUDE_TIES != 0 && pos != self.currentpos)
        {
            if self.plan.ordNumCols == 0 {
                return Ok(0);
            }
            if pos >= self.groupheadpos {
                self.update_grouptailpos(estate, fetch)?;
                if pos < self.grouptailpos {
                    return Ok(0);
                }
            }
        }
        Ok(1)
    }

    // calculate_frame_offsets (nodeWindowAgg.c); by-ref offset values get
    // C's query-lifespan datumCopy (the eval context resets below).
    pub(super) fn calculate_frame_offsets(
        &mut self,
        estate: &mut EStateData<'mcx>,
    ) -> PgResult<()> {
        debug_assert!(self.all_first);
        let fo = self.frameOptions;
        let mcx = estate.es_query_cxt;
        let ecxt = self.ps_ExprContext;
        if fo & FRAMEOPTION_START_OFFSET != 0 {
            let state = self
                .start_offset_state
                .as_deref_mut()
                .expect("startOffset ExprState");
            let nd = eval_offset_expr(state, estate, ecxt)?;
            if nd.isnull {
                return Err(frame_offset_null(true));
            }
            self.start_offset_value = if self.start_offset_byval {
                nd.value
            } else {
                datum_copy(mcx, nd.value, self.start_offset_typlen)?
            };
            if fo & (FRAMEOPTION_ROWS | FRAMEOPTION_GROUPS) != 0 && nd.value.as_i64() < 0 {
                return Err(frame_offset_negative(true));
            }
        }
        if fo & FRAMEOPTION_END_OFFSET != 0 {
            let state = self
                .end_offset_state
                .as_deref_mut()
                .expect("endOffset ExprState");
            let nd = eval_offset_expr(state, estate, ecxt)?;
            if nd.isnull {
                return Err(frame_offset_null(false));
            }
            self.end_offset_value = if self.end_offset_byval {
                nd.value
            } else {
                datum_copy(mcx, nd.value, self.end_offset_typlen)?
            };
            if fo & (FRAMEOPTION_ROWS | FRAMEOPTION_GROUPS) != 0 && nd.value.as_i64() < 0 {
                return Err(frame_offset_negative(false));
            }
        }
        estate.reset_expr_context(self.ps_ExprContext);
        self.all_first = false;
        Ok(())
    }

    pub(super) fn eval_arg_on_slot(
        &mut self,
        estate: &mut EStateData<'mcx>,
        perfunc_ix: usize,
        argno: usize,
        which: WhichSlot,
    ) -> PgResult<NullableDatum> {
        let Self {
            ref mut perfunc,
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
        ::executils::exec_eval_expr_with_subplans_outer(
            &mut perfunc[perfunc_ix].argstates[argno],
            slot,
            estate,
            tmpcontext,
        )
    }

    // WinGetFuncArgCurrent: evaluate on the current row (scan slot).
    pub(super) fn win_get_func_arg_current(
        &mut self,
        estate: &mut EStateData<'mcx>,
        perfunc_ix: usize,
        argno: usize,
    ) -> PgResult<NullableDatum> {
        let Self {
            ref mut perfunc,
            ref mut scan_slot,
            tmpcontext,
            ..
        } = *self;
        ::executils::exec_eval_expr_with_subplans_outer(
            &mut perfunc[perfunc_ix].argstates[argno],
            scan_slot,
            estate,
            tmpcontext,
        )
    }

    // WinGetFuncArgInPartition; the result may borrow tuplestore memory
    // (stable within the partition), so C's numfuncs>1 datumCopy is skipped.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn win_get_func_arg_in_partition<F>(
        &mut self,
        estate: &mut EStateData<'mcx>,
        fetch: &mut F,
        perfunc_ix: usize,
        argno: usize,
        relpos: i64,
        seektype: SeekType,
        set_mark: bool,
    ) -> PgResult<(NullableDatum, bool)>
    where
        F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
    {
        let abs_pos = match seektype {
            SeekType::Current => self.currentpos + relpos,
            SeekType::Head => relpos,
            SeekType::Tail => {
                self.spool_tuples(estate, fetch, -1)?;
                self.spooled_rows - 1 + relpos
            }
        };
        if !self.gettupleslot_at(estate, fetch, Some(perfunc_ix), abs_pos, WhichSlot::Temp1)? {
            return Ok((NullableDatum::null(), true));
        }
        if set_mark {
            self.set_mark_position(perfunc_ix, abs_pos)?;
        }
        let nd = self.eval_arg_on_slot(estate, perfunc_ix, argno, WhichSlot::Temp1)?;
        Ok((nd, false))
    }

    // WinGetFuncArgInFrame.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn win_get_func_arg_in_frame<F>(
        &mut self,
        estate: &mut EStateData<'mcx>,
        fetch: &mut F,
        perfunc_ix: usize,
        argno: usize,
        relpos: i64,
        seektype: SeekType,
        set_mark: bool,
    ) -> PgResult<(NullableDatum, bool)>
    where
        F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
    {
        let mut abs_pos;
        let mark_pos;
        let exclusion = self.frameOptions & FRAMEOPTION_EXCLUSION;
        match seektype {
            SeekType::Current => {
                return Err(internal(
                    "WINDOW_SEEK_CURRENT is not supported for WinGetFuncArgInFrame",
                ))
            }
            SeekType::Head => {
                if relpos < 0 {
                    return Ok((NullableDatum::null(), true));
                }
                self.update_frameheadpos(estate, fetch)?;
                abs_pos = self.frameheadpos + relpos;
                mark_pos = abs_pos;
                // Exclusion advances abs_pos only, never mark_pos: peer-group
                // changes must not seek before an already-set mark.
                match exclusion {
                    0 => {}
                    FRAMEOPTION_EXCLUDE_CURRENT_ROW => {
                        if abs_pos >= self.currentpos && self.currentpos >= self.frameheadpos {
                            abs_pos += 1;
                        }
                    }
                    FRAMEOPTION_EXCLUDE_GROUP => {
                        self.update_grouptailpos(estate, fetch)?;
                        if abs_pos >= self.groupheadpos && self.grouptailpos > self.frameheadpos {
                            let overlapstart = self.groupheadpos.max(self.frameheadpos);
                            abs_pos += self.grouptailpos - overlapstart;
                        }
                    }
                    FRAMEOPTION_EXCLUDE_TIES => {
                        self.update_grouptailpos(estate, fetch)?;
                        if abs_pos >= self.groupheadpos && self.grouptailpos > self.frameheadpos {
                            let overlapstart = self.groupheadpos.max(self.frameheadpos);
                            if abs_pos == overlapstart {
                                abs_pos = self.currentpos;
                            } else {
                                abs_pos += self.grouptailpos - overlapstart - 1;
                            }
                        }
                    }
                    _ => {
                        return Err(internal(format!(
                            "unrecognized frame option state: {:#x}",
                            self.frameOptions
                        )))
                    }
                }
            }
            SeekType::Tail => {
                if relpos > 0 {
                    return Ok((NullableDatum::null(), true));
                }
                self.update_frametailpos(estate, fetch)?;
                abs_pos = self.frametailpos - 1 + relpos;
                // With exclusion the mark can only go to the frame head: the
                // exclusion may fetch arbitrarily far back within the frame.
                match exclusion {
                    0 => {
                        mark_pos = abs_pos;
                    }
                    FRAMEOPTION_EXCLUDE_CURRENT_ROW => {
                        if abs_pos <= self.currentpos && self.currentpos < self.frametailpos {
                            abs_pos -= 1;
                        }
                        self.update_frameheadpos(estate, fetch)?;
                        if abs_pos < self.frameheadpos {
                            return Ok((NullableDatum::null(), true));
                        }
                        mark_pos = self.frameheadpos;
                    }
                    FRAMEOPTION_EXCLUDE_GROUP => {
                        self.update_grouptailpos(estate, fetch)?;
                        if abs_pos < self.grouptailpos && self.groupheadpos < self.frametailpos {
                            let overlapend = self.grouptailpos.min(self.frametailpos);
                            abs_pos -= overlapend - self.groupheadpos;
                        }
                        self.update_frameheadpos(estate, fetch)?;
                        if abs_pos < self.frameheadpos {
                            return Ok((NullableDatum::null(), true));
                        }
                        mark_pos = self.frameheadpos;
                    }
                    FRAMEOPTION_EXCLUDE_TIES => {
                        self.update_grouptailpos(estate, fetch)?;
                        if abs_pos < self.grouptailpos && self.groupheadpos < self.frametailpos {
                            let overlapend = self.grouptailpos.min(self.frametailpos);
                            if abs_pos == overlapend - 1 {
                                abs_pos = self.currentpos;
                            } else {
                                abs_pos -= overlapend - 1 - self.groupheadpos;
                            }
                        }
                        self.update_frameheadpos(estate, fetch)?;
                        if abs_pos < self.frameheadpos {
                            return Ok((NullableDatum::null(), true));
                        }
                        mark_pos = self.frameheadpos;
                    }
                    _ => {
                        return Err(internal(format!(
                            "unrecognized frame option state: {:#x}",
                            self.frameOptions
                        )))
                    }
                }
            }
        }
        if !self.gettupleslot_at(estate, fetch, Some(perfunc_ix), abs_pos, WhichSlot::Temp1)? {
            return Ok((NullableDatum::null(), true));
        }
        if self.row_is_in_frame(estate, fetch, abs_pos, WhichSlot::Temp1)? <= 0 {
            return Ok((NullableDatum::null(), true));
        }
        if set_mark {
            self.set_mark_position(perfunc_ix, mark_pos)?;
        }
        let nd = self.eval_arg_on_slot(estate, perfunc_ix, argno, WhichSlot::Temp1)?;
        Ok((nd, false))
    }
}
