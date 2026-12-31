//! Where the frame begins and ends (nodeWindowAgg.c, update_frameheadpos, update_frametailpos).

mod tail;

use super::*;

impl<'mcx> WindowAggStateData<'mcx> {
    // update_frameheadpos (nodeWindowAgg.c).
    pub(super) fn update_frameheadpos<F>(
        &mut self,
        estate: &mut EStateData<'mcx>,
        fetch: &mut F,
    ) -> PgResult<()>
    where
        F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
    {
        if self.framehead_valid {
            return Ok(());
        }
        let fo = self.frameOptions;
        let mcx = estate.es_query_cxt;
        if fo & FRAMEOPTION_START_UNBOUNDED_PRECEDING != 0 {
            self.frameheadpos = 0;
            self.framehead_valid = true;
        } else if fo & FRAMEOPTION_START_CURRENT_ROW != 0 {
            if fo & FRAMEOPTION_ROWS != 0 {
                self.frameheadpos = self.currentpos;
                self.framehead_valid = true;
            } else {
                debug_assert!(fo & (FRAMEOPTION_RANGE | FRAMEOPTION_GROUPS) != 0);
                if self.plan.ordNumCols == 0 {
                    self.frameheadpos = 0;
                    self.framehead_valid = true;
                    return Ok(());
                }
                if self.frameheadpos == 0 && self.framehead_slot.base().is_empty() {
                    let Self {
                        ref mut buffer,
                        ref mut framehead_slot,
                        framehead_ptr,
                        ..
                    } = *self;
                    let buffer = buffer.as_mut().unwrap();
                    buffer.select_read_pointer(framehead_ptr)?;
                    if !buffer.gettupleslot(true, true, framehead_slot, mcx)? {
                        return Err(end_of_tuplestore());
                    }
                }
                while !self.framehead_slot.base().is_empty() {
                    let peers = {
                        let Self {
                            ref mut framehead_slot,
                            ref mut scan_slot,
                            ref mut ord_eq,
                            tmpcontext,
                            ..
                        } = *self;
                        Self::are_peers(
                            estate,
                            ord_eq.as_deref_mut(),
                            tmpcontext,
                            framehead_slot,
                            scan_slot,
                        )?
                    };
                    if peers {
                        break;
                    }
                    self.frameheadpos += 1;
                    self.spool_tuples(estate, fetch, self.frameheadpos)?;
                    let more_rows = self.frameheadpos < self.spooled_rows;
                    let Self {
                        ref mut buffer,
                        ref mut framehead_slot,
                        framehead_ptr,
                        ..
                    } = *self;
                    let buffer = buffer.as_mut().unwrap();
                    buffer.select_read_pointer(framehead_ptr)?;
                    if !more_rows || !buffer.gettupleslot(true, true, framehead_slot, mcx)? {
                        exectuples::exec_clear_tuple(framehead_slot, mcx);
                        break;
                    }
                }
                self.framehead_valid = true;
            }
        } else if fo & FRAMEOPTION_START_OFFSET != 0 {
            if fo & FRAMEOPTION_ROWS != 0 {
                let mut offset = self.start_offset_value.as_i64();
                if fo & FRAMEOPTION_START_OFFSET_PRECEDING != 0 {
                    offset = -offset;
                }
                // Overflow means the frame head is beyond end of partition
                // (currentpos >= 0, so only positive overflow is possible).
                self.frameheadpos = self.currentpos.checked_add(offset).unwrap_or(i64::MAX);
                if self.frameheadpos < 0 {
                    self.frameheadpos = 0;
                } else if self.frameheadpos > self.currentpos + 1 {
                    self.spool_tuples(estate, fetch, self.frameheadpos - 1)?;
                    if self.frameheadpos > self.spooled_rows {
                        self.frameheadpos = self.spooled_rows;
                    }
                }
                self.framehead_valid = true;
            } else if fo & FRAMEOPTION_RANGE != 0 {
                debug_assert!(self.plan.ordNumCols == 1);
                let sort_col = self.plan.ordColIdx[0] as i32;
                let mut sub = fo & FRAMEOPTION_START_OFFSET_PRECEDING != 0;
                let mut less = false;
                if !self.plan.inRangeAsc {
                    sub = !sub;
                    less = true;
                }
                if self.frameheadpos == 0 && self.framehead_slot.base().is_empty() {
                    let Self {
                        ref mut buffer,
                        ref mut framehead_slot,
                        framehead_ptr,
                        ..
                    } = *self;
                    let buffer = buffer.as_mut().unwrap();
                    buffer.select_read_pointer(framehead_ptr)?;
                    if !buffer.gettupleslot(true, true, framehead_slot, mcx)? {
                        return Err(end_of_tuplestore());
                    }
                }
                while !self.framehead_slot.base().is_empty() {
                    let stop = {
                        let Self {
                            ref mut framehead_slot,
                            ref mut scan_slot,
                            ref mut start_in_range,
                            start_offset_value,
                            plan,
                            ..
                        } = *self;
                        let mut headisnull = false;
                        let mut currisnull = false;
                        let headval =
                            exectuples::slot_getattr(framehead_slot, sort_col, &mut headisnull);
                        let currval =
                            exectuples::slot_getattr(scan_slot, sort_col, &mut currisnull);
                        if headisnull || currisnull {
                            if plan.inRangeNullsFirst {
                                !headisnull || currisnull
                            } else {
                                headisnull || !currisnull
                            }
                        } else {
                            ::types_fmgr::function_call5_coll_in(
                                start_in_range.as_mut().unwrap(),
                                plan.inRangeColl,
                                mcx,
                                headval,
                                currval,
                                start_offset_value,
                                Datum::from_bool(sub),
                                Datum::from_bool(less),
                            )?
                            .as_bool()
                        }
                    };
                    if stop {
                        break;
                    }
                    self.frameheadpos += 1;
                    self.spool_tuples(estate, fetch, self.frameheadpos)?;
                    let more_rows = self.frameheadpos < self.spooled_rows;
                    let Self {
                        ref mut buffer,
                        ref mut framehead_slot,
                        framehead_ptr,
                        ..
                    } = *self;
                    let buffer = buffer.as_mut().unwrap();
                    buffer.select_read_pointer(framehead_ptr)?;
                    if !more_rows || !buffer.gettupleslot(true, true, framehead_slot, mcx)? {
                        exectuples::exec_clear_tuple(framehead_slot, mcx);
                        break;
                    }
                }
                self.framehead_valid = true;
            } else {
                debug_assert!(fo & FRAMEOPTION_GROUPS != 0);
                let offset = self.start_offset_value.as_i64();
                let minheadgroup = if fo & FRAMEOPTION_START_OFFSET_PRECEDING != 0 {
                    self.currentgroup - offset
                } else {
                    // Overflow: target group beyond i64 range, treat as
                    // infinity so the loop advances to end of partition.
                    self.currentgroup.checked_add(offset).unwrap_or(i64::MAX)
                };
                if self.frameheadpos == 0 && self.framehead_slot.base().is_empty() {
                    let Self {
                        ref mut buffer,
                        ref mut framehead_slot,
                        framehead_ptr,
                        ..
                    } = *self;
                    let buffer = buffer.as_mut().unwrap();
                    buffer.select_read_pointer(framehead_ptr)?;
                    if !buffer.gettupleslot(true, true, framehead_slot, mcx)? {
                        return Err(end_of_tuplestore());
                    }
                }
                while !self.framehead_slot.base().is_empty() {
                    if self.frameheadgroup >= minheadgroup {
                        break;
                    }
                    {
                        let Self {
                            ref mut temp_slot_2,
                            ref mut framehead_slot,
                            ..
                        } = *self;
                        exectuples::exec_copy_slot(temp_slot_2, framehead_slot, mcx, mcx)?;
                    }
                    self.frameheadpos += 1;
                    self.spool_tuples(estate, fetch, self.frameheadpos)?;
                    let more_rows = self.frameheadpos < self.spooled_rows;
                    let fetched = {
                        let Self {
                            ref mut buffer,
                            ref mut framehead_slot,
                            framehead_ptr,
                            ..
                        } = *self;
                        let buffer = buffer.as_mut().unwrap();
                        buffer.select_read_pointer(framehead_ptr)?;
                        more_rows && buffer.gettupleslot(true, true, framehead_slot, mcx)?
                    };
                    if !fetched {
                        exectuples::exec_clear_tuple(&mut self.framehead_slot, mcx);
                        break;
                    }
                    let peers = {
                        let Self {
                            ref mut temp_slot_2,
                            ref mut framehead_slot,
                            ref mut ord_eq,
                            tmpcontext,
                            ..
                        } = *self;
                        Self::are_peers(
                            estate,
                            ord_eq.as_deref_mut(),
                            tmpcontext,
                            temp_slot_2,
                            framehead_slot,
                        )?
                    };
                    if !peers {
                        self.frameheadgroup += 1;
                    }
                }
                exectuples::exec_clear_tuple(&mut self.temp_slot_2, mcx);
                self.framehead_valid = true;
            }
        } else {
            unreachable!()
        }
        Ok(())
    }
}
