//! Where the frame ends (nodeWindowAgg.c, update_frametailpos, update_grouptailpos).

use super::*;

impl<'mcx> WindowAggStateData<'mcx> {
    // update_frametailpos (nodeWindowAgg.c).
    pub(crate) fn update_frametailpos<F>(
        &mut self,
        estate: &mut EStateData<'mcx>,
        fetch: &mut F,
    ) -> PgResult<()>
    where
        F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
    {
        if self.frametail_valid {
            return Ok(());
        }
        let fo = self.frameOptions;
        let mcx = estate.es_query_cxt;
        if fo & FRAMEOPTION_END_UNBOUNDED_FOLLOWING != 0 {
            self.spool_tuples(estate, fetch, -1)?;
            self.frametailpos = self.spooled_rows;
            self.frametail_valid = true;
        } else if fo & FRAMEOPTION_END_CURRENT_ROW != 0 {
            if fo & FRAMEOPTION_ROWS != 0 {
                self.frametailpos = self.currentpos + 1;
                self.frametail_valid = true;
            } else {
                debug_assert!(fo & (FRAMEOPTION_RANGE | FRAMEOPTION_GROUPS) != 0);
                if self.plan.ordNumCols == 0 {
                    self.spool_tuples(estate, fetch, -1)?;
                    self.frametailpos = self.spooled_rows;
                    self.frametail_valid = true;
                    return Ok(());
                }
                if self.frametailpos == 0 && self.frametail_slot.base().is_empty() {
                    let Self {
                        ref mut buffer,
                        ref mut frametail_slot,
                        frametail_ptr,
                        ..
                    } = *self;
                    let buffer = buffer.as_mut().unwrap();
                    buffer.select_read_pointer(frametail_ptr)?;
                    if !buffer.gettupleslot(true, true, frametail_slot, mcx)? {
                        return Err(end_of_tuplestore());
                    }
                }
                while !self.frametail_slot.base().is_empty() {
                    if self.frametailpos > self.currentpos {
                        let peers = {
                            let Self {
                                ref mut frametail_slot,
                                ref mut scan_slot,
                                ref mut ord_eq,
                                tmpcontext,
                                ..
                            } = *self;
                            Self::are_peers(
                                estate,
                                ord_eq.as_deref_mut(),
                                tmpcontext,
                                frametail_slot,
                                scan_slot,
                            )?
                        };
                        if !peers {
                            break;
                        }
                    }
                    self.frametailpos += 1;
                    self.spool_tuples(estate, fetch, self.frametailpos)?;
                    let more_rows = self.frametailpos < self.spooled_rows;
                    let Self {
                        ref mut buffer,
                        ref mut frametail_slot,
                        frametail_ptr,
                        ..
                    } = *self;
                    let buffer = buffer.as_mut().unwrap();
                    buffer.select_read_pointer(frametail_ptr)?;
                    if !more_rows || !buffer.gettupleslot(true, true, frametail_slot, mcx)? {
                        exectuples::exec_clear_tuple(frametail_slot, mcx);
                        break;
                    }
                }
                self.frametail_valid = true;
            }
        } else if fo & FRAMEOPTION_END_OFFSET != 0 {
            if fo & FRAMEOPTION_ROWS != 0 {
                let mut offset = self.end_offset_value.as_i64();
                if fo & FRAMEOPTION_END_OFFSET_PRECEDING != 0 {
                    offset = -offset;
                }
                // Overflow means the frame tail is beyond end of partition
                // (currentpos >= 0, so only positive overflow is possible).
                self.frametailpos = self
                    .currentpos
                    .checked_add(offset)
                    .and_then(|v| v.checked_add(1))
                    .unwrap_or(i64::MAX);
                if self.frametailpos < 0 {
                    self.frametailpos = 0;
                } else if self.frametailpos > self.currentpos + 1 {
                    self.spool_tuples(estate, fetch, self.frametailpos - 1)?;
                    if self.frametailpos > self.spooled_rows {
                        self.frametailpos = self.spooled_rows;
                    }
                }
                self.frametail_valid = true;
            } else if fo & FRAMEOPTION_RANGE != 0 {
                debug_assert!(self.plan.ordNumCols == 1);
                let sort_col = self.plan.ordColIdx[0] as i32;
                let mut sub = fo & FRAMEOPTION_END_OFFSET_PRECEDING != 0;
                let mut less = true;
                if !self.plan.inRangeAsc {
                    sub = !sub;
                    less = false;
                }
                if self.frametailpos == 0 && self.frametail_slot.base().is_empty() {
                    let Self {
                        ref mut buffer,
                        ref mut frametail_slot,
                        frametail_ptr,
                        ..
                    } = *self;
                    let buffer = buffer.as_mut().unwrap();
                    buffer.select_read_pointer(frametail_ptr)?;
                    if !buffer.gettupleslot(true, true, frametail_slot, mcx)? {
                        return Err(end_of_tuplestore());
                    }
                }
                while !self.frametail_slot.base().is_empty() {
                    let stop = {
                        let Self {
                            ref mut frametail_slot,
                            ref mut scan_slot,
                            ref mut end_in_range,
                            end_offset_value,
                            plan,
                            ..
                        } = *self;
                        let mut tailisnull = false;
                        let mut currisnull = false;
                        let tailval =
                            exectuples::slot_getattr(frametail_slot, sort_col, &mut tailisnull);
                        let currval =
                            exectuples::slot_getattr(scan_slot, sort_col, &mut currisnull);
                        if tailisnull || currisnull {
                            if plan.inRangeNullsFirst {
                                !tailisnull
                            } else {
                                !currisnull
                            }
                        } else {
                            !::types_fmgr::function_call5_coll_in(
                                end_in_range.as_mut().unwrap(),
                                plan.inRangeColl,
                                mcx,
                                tailval,
                                currval,
                                end_offset_value,
                                Datum::from_bool(sub),
                                Datum::from_bool(less),
                            )?
                            .as_bool()
                        }
                    };
                    if stop {
                        break;
                    }
                    self.frametailpos += 1;
                    self.spool_tuples(estate, fetch, self.frametailpos)?;
                    let more_rows = self.frametailpos < self.spooled_rows;
                    let Self {
                        ref mut buffer,
                        ref mut frametail_slot,
                        frametail_ptr,
                        ..
                    } = *self;
                    let buffer = buffer.as_mut().unwrap();
                    buffer.select_read_pointer(frametail_ptr)?;
                    if !more_rows || !buffer.gettupleslot(true, true, frametail_slot, mcx)? {
                        exectuples::exec_clear_tuple(frametail_slot, mcx);
                        break;
                    }
                }
                self.frametail_valid = true;
            } else {
                debug_assert!(fo & FRAMEOPTION_GROUPS != 0);
                let offset = self.end_offset_value.as_i64();
                let maxtailgroup = if fo & FRAMEOPTION_END_OFFSET_PRECEDING != 0 {
                    self.currentgroup - offset
                } else {
                    // Overflow: target group beyond i64 range, treat as
                    // infinity so the loop advances to end of partition.
                    self.currentgroup.checked_add(offset).unwrap_or(i64::MAX)
                };
                if self.frametailpos == 0 && self.frametail_slot.base().is_empty() {
                    let Self {
                        ref mut buffer,
                        ref mut frametail_slot,
                        frametail_ptr,
                        ..
                    } = *self;
                    let buffer = buffer.as_mut().unwrap();
                    buffer.select_read_pointer(frametail_ptr)?;
                    if !buffer.gettupleslot(true, true, frametail_slot, mcx)? {
                        return Err(end_of_tuplestore());
                    }
                }
                while !self.frametail_slot.base().is_empty() {
                    if self.frametailgroup > maxtailgroup {
                        break;
                    }
                    {
                        let Self {
                            ref mut temp_slot_2,
                            ref mut frametail_slot,
                            ..
                        } = *self;
                        exectuples::exec_copy_slot(temp_slot_2, frametail_slot, mcx, mcx)?;
                    }
                    self.frametailpos += 1;
                    self.spool_tuples(estate, fetch, self.frametailpos)?;
                    let more_rows = self.frametailpos < self.spooled_rows;
                    let fetched = {
                        let Self {
                            ref mut buffer,
                            ref mut frametail_slot,
                            frametail_ptr,
                            ..
                        } = *self;
                        let buffer = buffer.as_mut().unwrap();
                        buffer.select_read_pointer(frametail_ptr)?;
                        more_rows && buffer.gettupleslot(true, true, frametail_slot, mcx)?
                    };
                    if !fetched {
                        exectuples::exec_clear_tuple(&mut self.frametail_slot, mcx);
                        break;
                    }
                    let peers = {
                        let Self {
                            ref mut temp_slot_2,
                            ref mut frametail_slot,
                            ref mut ord_eq,
                            tmpcontext,
                            ..
                        } = *self;
                        Self::are_peers(
                            estate,
                            ord_eq.as_deref_mut(),
                            tmpcontext,
                            temp_slot_2,
                            frametail_slot,
                        )?
                    };
                    if !peers {
                        self.frametailgroup += 1;
                    }
                }
                exectuples::exec_clear_tuple(&mut self.temp_slot_2, mcx);
                self.frametail_valid = true;
            }
        } else {
            unreachable!()
        }
        Ok(())
    }

    // update_grouptailpos (nodeWindowAgg.c); clobbers temp_slot_2.
    pub(crate) fn update_grouptailpos<F>(
        &mut self,
        estate: &mut EStateData<'mcx>,
        fetch: &mut F,
    ) -> PgResult<()>
    where
        F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
    {
        if self.grouptail_valid {
            return Ok(());
        }
        let mcx = estate.es_query_cxt;
        if self.plan.ordNumCols == 0 {
            self.spool_tuples(estate, fetch, -1)?;
            self.grouptailpos = self.spooled_rows;
            self.grouptail_valid = true;
            return Ok(());
        }
        debug_assert!(self.grouptailpos <= self.currentpos);
        self.buffer
            .as_mut()
            .unwrap()
            .select_read_pointer(self.grouptail_ptr)?;
        loop {
            self.grouptailpos += 1;
            self.spool_tuples(estate, fetch, self.grouptailpos)?;
            let fetched = {
                let Self {
                    ref mut buffer,
                    ref mut temp_slot_2,
                    ..
                } = *self;
                buffer
                    .as_mut()
                    .unwrap()
                    .gettupleslot(true, true, temp_slot_2, mcx)?
            };
            if !fetched {
                break;
            }
            if self.grouptailpos > self.currentpos {
                let peers = {
                    let Self {
                        ref mut temp_slot_2,
                        ref mut scan_slot,
                        ref mut ord_eq,
                        tmpcontext,
                        ..
                    } = *self;
                    Self::are_peers(
                        estate,
                        ord_eq.as_deref_mut(),
                        tmpcontext,
                        temp_slot_2,
                        scan_slot,
                    )?
                };
                if !peers {
                    break;
                }
            }
        }
        exectuples::exec_clear_tuple(&mut self.temp_slot_2, mcx);
        self.grouptail_valid = true;
        Ok(())
    }
}
