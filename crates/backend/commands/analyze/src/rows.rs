use ::mcx::{Mcx, PgVec};
use ::types_error::PgResult;
use ::types_slot::SlotData;
use ::types_tuple::HeapTupleData;

/// First and largest.
const PIECE: (usize, usize) = (8 << 10, 256 << 10);

/// Images one behind the other, without palloc's rounding; a replaced row's place goes to the next of its size.
pub(crate) struct RowImages<'mcx> {
    mcx: Mcx<'mcx>,
    at: *mut u8,
    left: usize,
    piece: usize,
    /// By words: a free place, which holds the next one's address.
    free: PgVec<'mcx, *mut u8>,
}

impl<'mcx> RowImages<'mcx> {
    pub(crate) fn new(mcx: Mcx<'mcx>) -> RowImages<'mcx> {
        RowImages {
            mcx,
            at: core::ptr::null_mut(),
            left: 0,
            piece: PIECE.0,
            free: PgVec::new_in(mcx),
        }
    }

    pub(crate) fn copy(&mut self, row: &HeapTupleData<'_>) -> PgResult<HeapTupleData<'mcx>> {
        let words = (row.t_len as usize).div_ceil(8);
        let to = match self.free.get(words).copied().filter(|p| !p.is_null()) {
            Some(p) => {
                // SAFETY: a place `free` took, whose first word it wrote.
                self.free[words] = unsafe { p.cast::<*mut u8>().read() };
                p
            }
            None => {
                if self.left < 8 * words {
                    self.left = self.piece.max(8 * words);
                    self.at = self.mcx.alloc_bytes(self.left)?.as_ptr();
                    self.piece = (2 * self.piece).min(PIECE.1);
                }
                let p = self.at;
                // SAFETY: the piece has `left` bytes from `at` on, `8 * words` at least.
                self.at = unsafe { p.add(8 * words) };
                self.left -= 8 * words;
                p
            }
        };
        // SAFETY: the row is readable for `t_len`; `to` is `8 * words` aligned bytes, this image's until `free`.
        unsafe {
            core::ptr::copy_nonoverlapping(row.header_ptr().cast::<u8>(), to, row.t_len as usize);
            Ok(HeapTupleData::from_raw_parts(
                to,
                row.t_len,
                row.t_self,
                row.t_tableOid,
            ))
        }
    }

    /// # Safety
    /// `row` is an image of this one's `copy`, given back once.
    pub(crate) unsafe fn free(&mut self, row: HeapTupleData<'mcx>) -> PgResult<()> {
        let words = (row.t_len as usize).div_ceil(8);
        if self.free.len() <= words {
            let more = words + 1 - self.free.len();
            self.free
                .try_reserve(more)
                .map_err(|_| self.mcx.oom(8 * more))?;
            self.free.resize(words + 1, core::ptr::null_mut());
        }
        let place = row.header_ptr().cast_mut().cast::<u8>();
        // SAFETY: the image's own place, over 8 bytes, unread from here on.
        unsafe { place.cast::<*mut u8>().write(self.free[words]) };
        self.free[words] = place;
        Ok(())
    }
}

pub(crate) fn copy_slot_tuple<'mcx>(
    mcx: Mcx<'mcx>,
    images: Option<&mut RowImages<'mcx>>,
    slot: &SlotData<'mcx>,
) -> PgResult<HeapTupleData<'mcx>> {
    let SlotData::BufferHeap(s) = slot else {
        panic!("acquire_sample_rows: non-buffer slot from analyze scan")
    };
    let src = s.base.tuple.as_ref().expect("stored sample tuple");
    if let Some(images) = images {
        return images.copy(src);
    }
    let owned = ::heaptuple::heap_copytuple(mcx, src)?;
    let (ptr, len, tid, oid) = (
        owned.image().as_ptr(),
        owned.as_tuple().t_len,
        owned.as_tuple().t_self,
        owned.as_tuple().t_tableOid,
    );
    core::mem::forget(owned);
    // SAFETY: just copied into `mcx`; forgotten, it lives as long.
    Ok(unsafe { HeapTupleData::from_raw_parts(ptr, len, tid, oid) })
}

pub(crate) fn is_short(raw: &[u8]) -> bool {
    raw[0] & 0x01 == 1 && raw[0] != 0x01
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy<'m>(images: &mut RowImages<'m>, r: &(Vec<u64>, usize)) -> HeapTupleData<'m> {
        // SAFETY: `r.1` readable bytes, aligned to 8, live through the call.
        images
            .copy(&unsafe {
                HeapTupleData::from_raw_parts(
                    r.0.as_ptr().cast(),
                    r.1 as u32,
                    Default::default(),
                    Default::default(),
                )
            })
            .unwrap()
    }

    #[test]
    fn rows_lie_packed_and_a_replaced_ones_place_is_used_again() {
        let ctx = ::mcx::MemoryContext::new("row images test");
        let mut images = RowImages::new(ctx.mcx());
        let row = |n: usize, fill: u8| {
            let mut w = vec![u64::from_ne_bytes([fill; 8]); n.div_ceil(8)];
            w[2] = 0;
            (w, n)
        };
        let bytes = |t: &HeapTupleData<'_>| {
            unsafe { core::slice::from_raw_parts(t.header_ptr().cast::<u8>(), t.t_len as usize) }
                .to_vec()
        };
        let source: Vec<_> = (0..3_000).map(|i| row(100 + i % 90, i as u8)).collect();
        let mut kept: Vec<_> = source.iter().map(|r| copy(&mut images, r)).collect();
        let at = |t: &HeapTupleData<'_>| t.header_ptr() as usize;
        let near = kept
            .windows(2)
            .filter(|w| at(&w[1]) == at(&w[0]) + (w[0].t_len as usize).next_multiple_of(8))
            .count();
        assert!(
            near > 2_980,
            "{near} of 2,999 rows right behind the one before"
        );
        for (i, r) in source.iter().enumerate().step_by(3) {
            let new = copy(&mut images, &row(r.1, !(i as u8)));
            let old = core::mem::replace(&mut kept[i], new);
            let place = at(&old);
            // SAFETY: a replaced copy.
            unsafe { images.free(old).unwrap() };
            let again = copy(&mut images, r);
            assert_eq!(at(&again), place, "a row of the same size takes the place");
            // SAFETY: as above
            unsafe { images.free(again).unwrap() };
        }
        for (i, (k, r)) in kept.iter().zip(&source).enumerate() {
            let fill = if i % 3 == 0 { !(i as u8) } else { i as u8 };
            assert_eq!(
                bytes(k),
                {
                    let w = row(r.1, fill);
                    w.0.iter()
                        .flat_map(|w| w.to_ne_bytes())
                        .take(r.1)
                        .collect::<Vec<_>>()
                },
                "row {i}"
            );
        }
    }
}
