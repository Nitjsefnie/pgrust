use gravity_abi::ctx::Ctx;
use gravity_driver::mem::spill_host::v4;
use gravity_driver::Error;

use super::owners;
use crate::ops::hashjoin::spill::pair::FIRST;

/// A reload buffer (`v4::take_reload`), doubling where its part's length was not known.
pub(crate) struct Buf {
    ctx: *mut Ctx,
    pub(crate) p: *mut u8,
    cap: usize,
    pub(crate) len: usize,
}

impl Buf {
    pub(crate) unsafe fn new(ctx: *mut Ctx, cap: usize) -> gravity_driver::Result<Buf> {
        let p = v4::take_reload(ctx, cap);
        if p.is_null() {
            return Err(Error::host(
                "gravity: a spill pair's reload buffer was refused",
            ));
        }
        Ok(Buf {
            ctx,
            p,
            cap,
            len: 0,
        })
    }

    /// A buffer with the room part `part` of `stream` takes, so that reading it draws no second one.
    pub(crate) unsafe fn for_part(
        ctx: *mut Ctx,
        stream: u64,
        part: u32,
    ) -> gravity_driver::Result<Buf> {
        match v4::part_bytes(ctx, stream, part) {
            v4::FAILED => Err(Error::host("gravity: a spill pair's part has no length")),
            b => Buf::new(ctx, b as usize + 8),
        }
    }

    unsafe fn reserve(&mut self, more: usize) -> gravity_driver::Result<()> {
        if self.len + more <= self.cap {
            return Ok(());
        }
        let n = Buf::new(self.ctx, (2 * self.cap).max(self.len + more))?;
        core::ptr::copy_nonoverlapping(self.p, n.p, self.len);
        v4::give(self.ctx, self.p);
        (self.p, self.cap) = (n.p, n.cap);
        Ok(())
    }

    /// Every owner's part `part` of `stream`.
    pub(super) unsafe fn read(
        ctx: *mut Ctx,
        stream: u64,
        part: u32,
    ) -> gravity_driver::Result<Buf> {
        let mut b = Buf::for_part(ctx, stream, part)?;
        for o in 0..owners(ctx, stream)? {
            b.read_owner(stream, o, part)?;
        }
        Ok(b)
    }

    /// Owner `o`'s part `part` of `stream` appended.
    pub(crate) unsafe fn read_owner(
        &mut self,
        stream: u64,
        o: usize,
        part: u32,
    ) -> gravity_driver::Result<()> {
        let h = match v4::open(self.ctx, stream, o, part) {
            v4::FAILED => return Err(Error::host("gravity: a spill pair's part did not open")),
            0 => return Ok(()),
            h => h as usize - 1,
        };
        loop {
            if self.len == self.cap {
                self.reserve(FIRST)?;
            }
            let got = v4::read(
                self.ctx,
                h,
                core::slice::from_raw_parts_mut(self.p.add(self.len), self.cap - self.len),
            );
            match got {
                v4::FAILED => return Err(Error::host("gravity: a spill pair's part read failed")),
                0 => return Ok(()),
                g => self.len += g as usize,
            }
        }
    }
}
