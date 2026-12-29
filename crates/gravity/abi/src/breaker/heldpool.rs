use super::{T1, T1_HDR, T1_RESERVED};

impl T1 {
    pub const fn held_blocks(&self) -> u32 {
        if self.flags & T1_RESERVED != 0 {
            return 0;
        }
        let words = (self.table_off as usize - T1_HDR - 12 * self.parts()) / 4;
        let fit = (self.limit - self.pool_off) as usize / self.block_bytes as usize;
        let most = if words < fit { words } else { fit };
        let room = (most as u32).saturating_sub(self.nblocks);
        if self.nblocks < room {
            self.nblocks
        } else {
            room
        }
    }

    /// # Safety
    /// No appender is open.
    pub unsafe fn open_held(this: *mut T1) -> bool {
        let more = (*this).held_blocks();
        (*this).nblocks += more;
        more != 0
    }

    /// # Safety
    /// No appender is open.
    pub unsafe fn hold_pool(this: *mut T1, bytes: u64) {
        let first = bytes.div_ceil((*this).block_bytes as u64);
        let fresh = (*this).len == 0
            && (*this).buffered == 0
            && (*this).next_block == 0
            && (*this).flushes == 0;
        if (*this).flags & T1_RESERVED == 0 && fresh && ((*this).nblocks as u64) > first {
            (*this).nblocks = first as u32;
        }
    }

    /// The table was emptied: `observe`'s window opens a turn from here, since a refill evicts nothing.
    pub const fn refills(&mut self) {
        self.win_at = self.inserts + self.cap as u64;
        self.win_ev = self.evictions;
    }
}
