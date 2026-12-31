//! Rows by their absolute number, counted from 0 at begin or clear: tell, seek, skip and trim (PostgreSQL e910ce98cd).
use super::*;

#[cfg(test)]
#[path = "position_tests.rs"]
mod tests;

impl Tuplestore {
    pub fn advance(&mut self, forward: bool) -> PgResult<bool> {
        self.skiptuples(1, forward)
    }

    pub fn skiptuples(&mut self, ntuples: i64, forward: bool) -> PgResult<bool> {
        if ntuples <= 0 {
            return Ok(true);
        }
        self.0.with_mut(|st| {
            let at_eof = st.active().eof_reached;
            if forward {
                if at_eof {
                    return Ok(false);
                }
                let row = st.active().row;
                let limit = st.tuples + 1 - row;
                return Ok(st.seek(row + limit.min(ntuples))? && ntuples < limit);
            }
            debug_assert!(st.active().eflags & EXEC_FLAG_BACKWARD != 0);
            // The first backward step from EOF goes onto the last tuple.
            if at_eof {
                st.seek(st.tuples)?;
            }
            let (n, row) = (ntuples - i64::from(at_eof), st.active().row);
            let limit = row - st.rowstrimmed;
            Ok(st.seek(row - limit.min(n))? && n < limit)
        })
    }

    /// The active pointer's absolute row; `tuple_count() + 1` at EOF.
    pub fn tell(&self) -> i64 {
        self.0.with(|st| st.tell())
    }

    /// Moves the active pointer to an absolute row as `tell` gives it; false, unmoved, for a row trimmed away or past EOF.
    pub fn seek(&mut self, row: i64) -> PgResult<bool> {
        self.0.with_mut(|st| st.seek(row))
    }

    pub fn trim(&mut self) {
        self.0.with_mut(|st| {
            if st.eflags & EXEC_FLAG_REWIND != 0 || st.status != TupStoreStatus::InMem {
                return;
            }
            st.check_rows();
            let count = st.memtuples.len();
            let oldest = st
                .readptrs
                .iter()
                .filter(|rp| !rp.eof_reached)
                .map(|rp| rp.current);
            let nremove = oldest.fold(count, usize::min);
            if nremove <= st.memtupdeleted {
                return;
            }
            st.updatemax();
            st.release_heldtuple();
            for i in st.memtupdeleted..nremove - 1 {
                st.free_tuple(st.memtuples[i]);
            }
            // A slot may still borrow the last one: it leaves the store now and is freed by the next trim.
            st.heldtuple = st.memtuples[nremove - 1];
            st.rowstrimmed += (nremove - st.memtupdeleted) as i64;
            st.memtupdeleted = nremove;
            if nremove < count / 8 {
                return;
            }
            st.memtuples.copy_within(nremove.., 0);
            st.memtuples.truncate(count - nremove);
            st.memtupdeleted = 0;
            for rp in st.readptrs.iter_mut() {
                if !rp.eof_reached {
                    rp.current -= nremove;
                }
            }
            st.check_rows();
        })
    }
}

impl TuplestoreData<'_> {
    fn active(&self) -> &ReadPointer {
        &self.readptrs[self.activeptr]
    }

    fn tell(&self) -> i64 {
        let rp = self.active();
        if rp.eof_reached {
            self.tuples + 1
        } else {
            rp.row
        }
    }

    fn seek(&mut self, row: i64) -> PgResult<bool> {
        self.check_rows();
        if row < self.rowstrimmed || row > self.tuples + 1 {
            return Ok(false);
        }
        let cur = self.tell();
        if row == cur {
            return Ok(true);
        }
        debug_assert!(row > cur || self.active().eflags & EXEC_FLAG_BACKWARD != 0);
        let active = self.activeptr;
        if self.status == TupStoreStatus::InMem {
            let base = self.tuples - self.memtuples.len() as i64;
            let rp = &mut self.readptrs[active];
            rp.eof_reached = row > self.tuples;
            if !rp.eof_reached {
                rp.row = row;
                rp.current = (row - base) as usize;
            }
            return Ok(true);
        }
        if self.status == TupStoreStatus::WriteFile {
            self.switch_to_readfile()?;
        }
        if self.readptrs[active].eof_reached {
            self.readptrs[active].eof_reached = false;
            self.readptrs[active].row = self.tuples;
        }
        while self.readptrs[active].row < row {
            if !self.step_forward()? {
                debug_assert!(self.readptrs[active].row == self.tuples);
                self.readptrs[active].eof_reached = true;
                return Ok(true);
            }
            self.readptrs[active].row += 1;
            cfi()?;
        }
        while self.readptrs[active].row > row {
            self.step_backward()?;
            self.readptrs[active].row -= 1;
            cfi()?;
        }
        Ok(true)
    }

    pub(super) fn switch_to_readfile(&mut self) -> PgResult<()> {
        let rp = *self.active();
        let file = self.myfile.as_mut().expect("WriteFile without file");
        (self.writepos_file, self.writepos_offset) = file.tell();
        if !rp.eof_reached && file.seek(rp.file, rp.offset, SEEK_SET)? != 0 {
            return Err(seek_failed());
        }
        self.status = TupStoreStatus::ReadFile;
        Ok(())
    }

    /// False, unmoved, at the end of the file.
    fn step_forward(&mut self) -> PgResult<bool> {
        let tuplen = i64::from(self.getlen(true)?);
        if tuplen == 0 {
            return Ok(false);
        }
        let word = mem::size_of::<u32>() as i64;
        self.move_by(if self.backward { tuplen } else { tuplen - word })?;
        Ok(true)
    }

    fn step_backward(&mut self) -> PgResult<()> {
        debug_assert!(self.backward);
        let word = mem::size_of::<u32>() as i64;
        self.move_by(-word)?;
        let tuplen = i64::from(self.getlen(false)?);
        self.move_by(-(tuplen + word))
    }

    fn move_by(&mut self, bytes: i64) -> PgResult<()> {
        let file = self.myfile.as_mut().expect("ReadFile without file");
        if file.seek(0, bytes, SEEK_CUR)? != 0 {
            return Err(seek_failed());
        }
        Ok(())
    }

    fn free_tuple(&mut self, tuple: *mut MinimalTupleData) {
        // SAFETY: live tuplecontext image; header read.
        let len = unsafe { (*tuple).t_len } as usize;
        self.avail_mem += generation_chunk_space(len);
        // SAFETY: the put paths allocate exactly t_len MAXALIGN'd bytes in tuplecontext (heaptuple alloc_image, extra 0);
        // the tuple lies before every read pointer, so no reader reaches it.
        unsafe {
            self.tuplecontext.mcx().deallocate(
                core::ptr::NonNull::new_unchecked(tuple.cast::<u8>()),
                core::alloc::Layout::from_size_align_unchecked(len, 8),
            )
        };
    }

    pub(super) fn release_heldtuple(&mut self) {
        let held = mem::replace(&mut self.heldtuple, ptr::null_mut());
        if !held.is_null() {
            self.free_tuple(held);
        }
    }

    /// Debug builds: every pointer's row agrees with where it points.
    pub(super) fn check_rows(&self) {
        if !cfg!(debug_assertions) {
            return;
        }
        let in_mem = self.status == TupStoreStatus::InMem;
        let base = self.tuples - self.memtuples.len() as i64;
        assert!(!in_mem || base == self.rowstrimmed - self.memtupdeleted as i64);
        for rp in self.readptrs.iter().filter(|rp| !rp.eof_reached) {
            assert!(rp.row >= self.rowstrimmed && rp.row <= self.tuples);
            assert!(!in_mem || rp.row == base + rp.current as i64);
        }
    }
}
