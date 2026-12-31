//! A partition's rows in their tuplestore (nodeWindowAgg.c, begin_partition, spool_tuples).

use super::*;

impl<'mcx> WindowAggStateData<'mcx> {
    // prepare_tuplestore (nodeWindowAgg.c): the agg read pointer gets
    // BACKWARD capability when the frame head can move (restart re-reads).
    pub(super) fn prepare_tuplestore(&mut self) -> PgResult<()> {
        debug_assert!(self.buffer.is_none());
        let work_mem = init_small::globals::work_mem();
        let mut buffer = Tuplestore::begin_heap(false, false, work_mem);
        buffer.set_eflags(0)?;
        if self.numaggs > 0 {
            let mut flags = 0;
            if self.frameOptions & FRAMEOPTION_START_UNBOUNDED_PRECEDING == 0
                || self.frameOptions & FRAMEOPTION_EXCLUSION != 0
            {
                self.agg_mark_active = true;
                self.agg_markptr = buffer.alloc_read_pointer(0)?;
                flags |= EXEC_FLAG_BACKWARD;
            }
            self.agg_readptr = buffer.alloc_read_pointer(flags)?;
        }
        for pf in self.perfunc.iter_mut() {
            if !matches!(pf.kind, WfKind::PlainAgg { .. }) {
                pf.markptr = buffer.alloc_read_pointer(0)?;
                pf.readptr = buffer.alloc_read_pointer(EXEC_FLAG_BACKWARD)?;
            }
        }
        if self.frameOptions & (FRAMEOPTION_RANGE | FRAMEOPTION_GROUPS) != 0 {
            if (self.frameOptions & FRAMEOPTION_START_CURRENT_ROW != 0 && self.plan.ordNumCols != 0)
                || self.frameOptions & FRAMEOPTION_START_OFFSET != 0
            {
                self.framehead_ptr = buffer.alloc_read_pointer(0)?;
            }
            if (self.frameOptions & FRAMEOPTION_END_CURRENT_ROW != 0 && self.plan.ordNumCols != 0)
                || self.frameOptions & FRAMEOPTION_END_OFFSET != 0
            {
                self.frametail_ptr = buffer.alloc_read_pointer(0)?;
            }
        }
        if self.frameOptions & (FRAMEOPTION_EXCLUDE_GROUP | FRAMEOPTION_EXCLUDE_TIES) != 0
            && self.plan.ordNumCols != 0
        {
            self.grouptail_ptr = buffer.alloc_read_pointer(0)?;
        }
        self.buffer = Some(buffer);
        Ok(())
    }

    pub(super) fn begin_partition<F>(
        &mut self,
        estate: &mut EStateData<'mcx>,
        fetch: &mut F,
    ) -> PgResult<()>
    where
        F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
    {
        let mcx = estate.es_query_cxt;
        self.partition_spooled = false;
        self.framehead_valid = false;
        self.frametail_valid = false;
        self.grouptail_valid = false;
        self.spooled_rows = 0;
        self.currentpos = 0;
        self.frameheadpos = 0;
        self.frametailpos = 0;
        self.currentgroup = 0;
        self.frameheadgroup = 0;
        self.frametailgroup = 0;
        self.groupheadpos = 0;
        self.grouptailpos = -1;
        self.agg_row_valid = false;
        exectuples::exec_clear_tuple(&mut self.agg_row_slot, mcx);
        exectuples::exec_clear_tuple(&mut self.framehead_slot, mcx);
        exectuples::exec_clear_tuple(&mut self.frametail_slot, mcx);

        if !self.first_part_valid {
            match fetch(estate)? {
                Some(outer_id) => {
                    let outer_slot = estate.slot_mut(outer_id);
                    exectuples::exec_copy_slot(
                        &mut self.first_part_slot,
                        outer_slot,
                        self.first_part_mcx,
                        mcx,
                    )?;
                    self.first_part_valid = true;
                }
                None => {
                    self.partition_spooled = true;
                    self.more_partitions = false;
                    return Ok(());
                }
            }
        }
        if self.buffer.is_none() {
            self.prepare_tuplestore()?;
        }
        self.next_partition = false;

        if self.numaggs > 0 {
            self.agg_markpos = 0;
            self.aggregatedbase = 0;
            self.aggregatedupto = 0;
        }
        for pf in self.perfunc.iter_mut() {
            if !matches!(pf.kind, WfKind::PlainAgg { .. }) {
                pf.markpos = 0;
                pf.rank = 0;
                pf.ntile = 0;
                pf.rows_per_bucket = 0;
                pf.boundary = 0;
                pf.remainder = 0;
            }
        }
        self.buffer
            .as_mut()
            .unwrap()
            .puttupleslot(&mut self.first_part_slot, mcx)?;
        self.spooled_rows += 1;
        Ok(())
    }

    // spool_tuples.
    pub(super) fn spool_tuples<F>(
        &mut self,
        estate: &mut EStateData<'mcx>,
        fetch: &mut F,
        pos: i64,
    ) -> PgResult<()>
    where
        F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
    {
        if self.buffer.is_none() || self.partition_spooled {
            return Ok(());
        }
        // Pass-through exhausts the partition; STRICT (top window) discards
        // the tuples, no node above needs them.
        let pos = if self.status != WaStatus::Run {
            debug_assert!(matches!(
                self.status,
                WaStatus::PassThrough | WaStatus::PassThroughStrict
            ));
            -1
        } else if !self.buffer.as_ref().unwrap().in_memory() {
            -1
        } else {
            pos
        };
        let mcx = estate.es_query_cxt;
        while self.spooled_rows <= pos || pos == -1 {
            let Some(outer_id) = fetch(estate)? else {
                self.partition_spooled = true;
                self.more_partitions = false;
                break;
            };
            if self.plan.partNumCols > 0 {
                let same = {
                    let eq = self
                        .part_eq
                        .as_deref_mut()
                        .expect("partNumCols > 0 has part_eq");
                    if expr_needs_driver(eq) {
                        exec_qual_inner_outer_id(
                            eq,
                            estate,
                            self.tmpcontext,
                            outer_id,
                            &mut self.first_part_slot,
                        )?
                    } else {
                        let outer_slot = estate.slot_mut(outer_id);
                        let mut slots = EvalSlots {
                            scan: None,
                            inner: Some(&mut self.first_part_slot),
                            outer: Some(outer_slot),
                        };
                        exec_qual(Some(eq), &mut slots)?
                    }
                };
                estate.reset_expr_context(self.tmpcontext);
                if !same {
                    let outer_slot = estate.slot_mut(outer_id);
                    exectuples::exec_copy_slot(
                        &mut self.first_part_slot,
                        outer_slot,
                        self.first_part_mcx,
                        mcx,
                    )?;
                    self.partition_spooled = true;
                    self.more_partitions = true;
                    break;
                }
            }
            if self.status != WaStatus::PassThroughStrict {
                let outer_slot = estate.slot_mut(outer_id);
                self.buffer
                    .as_mut()
                    .unwrap()
                    .puttupleslot(outer_slot, mcx)?;
                self.spooled_rows += 1;
            }
        }
        Ok(())
    }

    pub(super) fn release_partition(&mut self, estate: &mut EStateData<'mcx>) {
        let mcx = estate.es_query_cxt;
        // Rank/ntile state lives in perfunc (C: partcontext localmem); C's
        // aggcontext resets here are deferred to the currentpos==0 restart,
        // which is unconditional on a partition's first evaluation.
        if let Some(buffer) = self.buffer.as_mut() {
            buffer.clear();
        }
        exectuples::exec_clear_tuple(&mut self.scan_slot, mcx);
        self.agg_row_valid = false;
        exectuples::exec_clear_tuple(&mut self.agg_row_slot, mcx);
        self.partition_spooled = false;
        self.next_partition = true;
    }

    // are_peers: no ORDER BY means all partition rows are peers.
    pub(super) fn are_peers(
        estate: &mut EStateData<'mcx>,
        ord_eq: Option<&mut ExprState<'mcx>>,
        tmpcontext: EcxtId,
        slot1: &mut SlotData<'mcx>,
        slot2: &mut SlotData<'mcx>,
    ) -> PgResult<bool> {
        let Some(ord_eq) = ord_eq else {
            return Ok(true);
        };
        let r = if expr_needs_driver(ord_eq) {
            exec_qual_two_slots(ord_eq, estate, tmpcontext, slot1, slot2)?
        } else {
            let mut slots = EvalSlots {
                scan: None,
                inner: Some(slot2),
                outer: Some(slot1),
            };
            exec_qual(Some(ord_eq), &mut slots)?
        };
        estate.reset_expr_context(tmpcontext);
        Ok(r)
    }

    // window_gettupleslot by the row's absolute number: fetches use copy=true, matching upstream
    // nodeWindowAgg.c.
    pub(super) fn gettupleslot_at<F>(
        &mut self,
        estate: &mut EStateData<'mcx>,
        fetch: &mut F,
        perfunc_ix: Option<usize>,
        pos: i64,
        which_slot: WhichSlot,
    ) -> PgResult<bool>
    where
        F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
    {
        // window_gettupleslot (nodeWindowAgg.c:3219): often called repeatedly
        // in a row (frame scans, peer walks, aggregate restarts), so the
        // CHECK_FOR_INTERRUPTS here keeps a long inner loop cancellable.
        if init_small::globals::InterruptPending() {
            postgres_seams::check_for_interrupts::call()?;
        }
        if pos < 0 {
            return Ok(false);
        }
        self.spool_tuples(estate, fetch, pos)?;
        if pos >= self.spooled_rows {
            return Ok(false);
        }
        let (readptr, markpos) = match perfunc_ix {
            Some(i) => {
                let pf = &self.perfunc[i];
                (pf.readptr, pf.markpos)
            }
            None => (self.agg_readptr, self.agg_markpos),
        };
        if pos < markpos {
            return Err(internal(
                "cannot fetch row before WindowObject's mark position",
            ));
        }
        let mcx = estate.es_query_cxt;
        let buffer = self.buffer.as_mut().unwrap();
        buffer.select_read_pointer(readptr)?;
        if !buffer.seek(pos)? {
            return Err(end_of_tuplestore());
        }
        let slot = match which_slot {
            WhichSlot::AggRow => &mut self.agg_row_slot,
            WhichSlot::Temp1 => &mut self.temp_slot_1,
            WhichSlot::Temp2 => &mut self.temp_slot_2,
        };
        if !buffer.gettupleslot(true, true, slot, mcx)? {
            return Err(end_of_tuplestore());
        }
        Ok(true)
    }

    // WinSetMarkPosition (nodeWindowAgg.c:3365): the mark read pointer
    // advances so tuplestore_trim can drop rows before it, then the read
    // pointer so later fetches never seek before the mark.
    pub(super) fn set_mark_position(&mut self, perfunc_ix: usize, markpos: i64) -> PgResult<()> {
        let pf = &mut self.perfunc[perfunc_ix];
        let buffer = self.buffer.as_mut().unwrap();
        Self::set_winobj_mark(buffer, pf.markptr, pf.readptr, &mut pf.markpos, markpos)
    }

    pub(super) fn set_agg_mark_position(&mut self, markpos: i64) -> PgResult<()> {
        let buffer = self.buffer.as_mut().unwrap();
        Self::set_winobj_mark(
            buffer,
            self.agg_markptr,
            self.agg_readptr,
            &mut self.agg_markpos,
            markpos,
        )
    }

    pub(super) fn set_winobj_mark(
        buffer: &mut Tuplestore,
        markptr: i32,
        readptr: i32,
        cur_markpos: &mut i64,
        markpos: i64,
    ) -> PgResult<()> {
        if markpos < *cur_markpos {
            return Err(internal(
                "cannot move WindowObject's mark position backward",
            ));
        }
        *cur_markpos = markpos;
        // Not past the rows stored so far: a pointer at EOF would jump over the ones to come.
        let target = markpos.min(buffer.tuple_count());
        buffer.select_read_pointer(markptr)?;
        debug_assert!(buffer.tell() <= target);
        if !buffer.seek(target)? {
            return Err(end_of_tuplestore());
        }
        buffer.select_read_pointer(readptr)?;
        if buffer.tell() < target && !buffer.seek(target)? {
            return Err(end_of_tuplestore());
        }
        Ok(())
    }

    // WinRowsArePeers over the perfunc's read pointer.
    pub(super) fn rows_are_peers<F>(
        &mut self,
        estate: &mut EStateData<'mcx>,
        fetch: &mut F,
        perfunc_ix: usize,
        pos1: i64,
        pos2: i64,
    ) -> PgResult<bool>
    where
        F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
    {
        if self.plan.ordNumCols == 0 {
            return Ok(true);
        }
        if !self.gettupleslot_at(estate, fetch, Some(perfunc_ix), pos1, WhichSlot::Temp1)? {
            return Err(internal(format!(
                "specified position is out of window: {pos1}"
            )));
        }
        if !self.gettupleslot_at(estate, fetch, Some(perfunc_ix), pos2, WhichSlot::Temp2)? {
            return Err(internal(format!(
                "specified position is out of window: {pos2}"
            )));
        }
        let Self {
            ref mut temp_slot_1,
            ref mut temp_slot_2,
            ref mut ord_eq,
            tmpcontext,
            ..
        } = *self;
        Self::are_peers(
            estate,
            ord_eq.as_deref_mut(),
            tmpcontext,
            temp_slot_1,
            temp_slot_2,
        )
    }

    // rank_up (windowfuncs.c): peer check against the prior row, then the
    // mark advances to the current row.
    pub(super) fn rank_up<F>(
        &mut self,
        estate: &mut EStateData<'mcx>,
        fetch: &mut F,
        perfunc_ix: usize,
    ) -> PgResult<bool>
    where
        F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
    {
        let curpos = self.currentpos;
        let mut up = false;
        if self.perfunc[perfunc_ix].rank == 0 {
            debug_assert!(curpos == 0);
            self.perfunc[perfunc_ix].rank = 1;
        } else {
            debug_assert!(curpos > 0);
            up = !self.rows_are_peers(estate, fetch, perfunc_ix, curpos - 1, curpos)?;
        }
        self.set_mark_position(perfunc_ix, curpos)?;
        Ok(up)
    }
}
