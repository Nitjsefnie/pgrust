use super::*;
use gravity_abi::breaker::{OWNERTOP_HDR, THR_RUNS};
use pgsync::{Mutex, MutexGuard};

/// The partitions full owners left; another's region may have room.
pub struct Left {
    parts: Mutex<Vec<u32>>, // alloc: Exec
    full: [AtomicBool; SLOTS],
}

impl Default for Left {
    fn default() -> Left {
        let full = core::array::from_fn(|_| AtomicBool::new(false));
        Left {
            parts: Mutex::default(),
            full,
        }
    }
}

impl Left {
    fn parts(&self) -> MutexGuard<'_, Vec<u32>> {
        self.parts.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn count(&self) -> usize {
        self.parts().len()
    }

    /// The next partition owner `o` may take; none once its region is full.
    pub fn take(&self, o: u16) -> Option<u32> {
        if self.full[o as usize].load(Ordering::Acquire) {
            return None;
        }
        self.parts().pop()
    }

    /// `part` folded by owner `o`, or left.
    pub(super) fn fold(
        &self,
        merge: &dyn Merge,
        o: u16,
        region: crate::sink::Region,
        part: u32,
        fold: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        if !self.full[o as usize].load(Ordering::Acquire) {
            let mut before = Vec::new(); // alloc: Exec
            raw::owner_save(region, OWNERTOP_HDR, &mut before);
            let runs = || raw::owner_top(region).thr == THR_RUNS;
            match fold() {
                Err(Error::Unsupported(UNSUPPORTED_SCRATCH))
                    if runs() && merge.unfolds() && raw::owner_restore(region, &before) =>
                {
                    self.full[o as usize].store(true, Ordering::Release);
                }
                r => return r,
            }
        }
        self.parts().push(part); // alloc: Exec
        Ok(())
    }
}

impl Open<'_> {
    /// A full owner's partitions go to `left`.
    #[allow(clippy::too_many_arguments)]
    pub fn own_or_leave(
        &self,
        merge: &dyn Merge,
        ordinal: u16,
        pbits: u8,
        lo: u32,
        hi: u32,
        opened: &AtomicBool,
        left: Option<&Left>,
    ) -> Result<()> {
        let mut partials: [Partial<'_>; SLOTS] = [EMPTY; SLOTS];
        let n = self.partials(&mut partials[..self.width.min(SLOTS as u16) as usize]);
        let region = self.owner_region(ordinal);
        if !opened.swap(true, Ordering::AcqRel) {
            merge.open_owner(region, ordinal)?;
        }
        // a slot no claim reached binds first (D4695)
        raw::bind_pending(self.slot(ordinal))?;
        let site = self.owner_site(ordinal);
        let partials = &partials[..n];
        self.own_with(merge, ordinal, pbits, lo, hi, partials, site, 1, left)
    }
}
