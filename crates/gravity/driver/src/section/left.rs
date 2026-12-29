use super::*;
use std::sync::Mutex;

/// The partitions of a one-round owner phase that full owners left. A thread claims partitions as fast as it folds them, so
/// one may claim more than its region was cut for while the others' have room.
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
    fn parts(&self) -> std::sync::MutexGuard<'_, Vec<u32>> {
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
            let before = raw::owner_head(region);
            match fold() {
                Err(Error::Unsupported(UNSUPPORTED_SCRATCH)) if merge.unfold(region, &before) => {
                    self.full[o as usize].store(true, Ordering::Release);
                }
                r => return r,
            }
        }
        self.parts().push(part); // alloc: Exec
        Ok(())
    }
}
