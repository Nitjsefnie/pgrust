use super::{RunReader, SpillTable};
use crate::Result;

impl SpillTable {
    pub fn owners(&self, slot: u8) -> usize {
        self.streams[slot as usize].files.len()
    }

    pub fn open_stored(
        &self,
        slot: u8,
        index: usize,
        part: u32,
    ) -> Result<Option<Box<dyn RunReader>>> {
        // never beside a write, which can hold the lock through an I/O stall: the wait polls for a cancel
        let mut step = cancelpoll::step("spill open_stored: the stored file's lock");
        let _io = cancelpoll::lock_or_cancel(&mut step, &self.stored_io)?;
        match self.streams[slot as usize].files.get(index) {
            Some(Some(f)) => f.open_part(part),
            _ => Ok(None),
        }
    }

    /// The bytes of `part` in every owner's file.
    pub fn stored_bytes(&self, slot: u8, part: u32) -> Result<u64> {
        let mut step = cancelpoll::step("spill stored_bytes: the stored files' lock");
        let _io = cancelpoll::lock_or_cancel(&mut step, &self.stored_io)?;
        Ok(self.streams[slot as usize]
            .files
            .iter()
            .flatten()
            .map(|f| f.part_bytes(part))
            .sum())
    }
}
