use super::{Fences, Records};
use crate::{Error, Result};

impl Records {
    /// The records' next `bytes` bytes.
    pub fn append(&mut self, bytes: usize, out: &mut Vec<u64>) -> Result<()> {
        let held = (self.hi - self.lo).min(bytes);
        out.reserve(bytes / 8); // alloc: Exec
        out.extend_from_slice(&self.buf[self.lo / 8..(self.lo + held) / 8]); // alloc: Exec
        self.lo += held;
        let from = out.len();
        out.resize(from + (bytes - held) / 8, 0); // alloc: Exec
                                                  // SAFETY: the words as bytes.
        let mut left = unsafe {
            core::slice::from_raw_parts_mut(out[from..].as_mut_ptr() as *mut u8, bytes - held)
        };
        while !left.is_empty() {
            let n = match &mut self.r {
                Some(r) => r.read(left)?,
                None => 0,
            };
            if n == 0 {
                return Err(Error::host(
                    "gravity: spill: a run ends before its fences' rows",
                ));
            }
            left = &mut left[n..];
        }
        Ok(())
    }
}

impl Fences {
    /// Where the coded run goes on after fence `i`'s record: a block's offset, and the raw bytes of it before.
    pub(crate) fn resume(&self, i: usize) -> (u64, usize) {
        (self.at[i].at, self.at[i].skip as usize)
    }

    /// Whether the run's blocks hold its records as they are, all of one length.
    pub(crate) fn plain(&self) -> bool {
        !self.compact && self.shape.var.is_none()
    }
}
