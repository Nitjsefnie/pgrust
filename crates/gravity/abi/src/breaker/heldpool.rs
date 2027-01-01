use super::{T1, T1_FOLD_FIRST, T1_HDR};

impl T1 {
    pub const fn held_blocks(&self) -> u32 {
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
        if fresh && ((*this).nblocks as u64) > first {
            (*this).nblocks = first as u32;
        }
    }

    /// Doubled, but not past `T1_FOLD_FIRST` unfolded; 0: spent.
    pub const fn pool_growth(&self) -> u64 {
        let room = self.reserved_blocks().saturating_sub(self.nblocks);
        let first =
            (T1_FOLD_FIRST.div_ceil(self.block_bytes as u64) as u32).saturating_sub(self.nblocks);
        let step = if first != 0 && first < self.nblocks {
            first
        } else {
            self.nblocks
        };
        let more = if step < room { step } else { room };
        more as u64 * self.block_bytes as u64
    }

    pub fn free_tail(&self) -> (*const u8, usize) {
        (
            self.block_ptr(self.next_block),
            (self.nblocks - self.next_block) as usize * self.block_bytes as usize,
        )
    }

    /// The table was emptied: the next window opens a turn later.
    pub const fn refills(&mut self) {
        self.win_at = self.inserts + self.cap as u64;
        self.win_ev = self.evictions;
    }
}
