use super::{Datum, Store};
use types_error::PgResult;

/// A last copy in the newest segment.
#[derive(Clone, Copy)]
pub(crate) struct Kept {
    at: *const u8,
    size: usize,
}

pub(crate) const NONE: Kept = Kept {
    at: core::ptr::null(),
    size: 0,
};

const TWINS: usize = 8;

impl Store {
    /// The `i`th by-reference cell's copy, or that of an earlier cell with the same datum: an argument that is a column.
    /// # Safety
    /// `p`, being stored at `at`, holds `d`.
    pub(super) unsafe fn keep(
        &mut self,
        i: usize,
        d: Datum,
        (p, at): (*const u64, *const u64),
    ) -> PgResult<Datum> {
        let typlen = self.cols[self.byref[i]].0;
        let nulls = at.add(self.cols.len()) as *const u8;
        let twin = |&&k: &&usize| {
            p.add(k).read() == d.as_u64() && nulls.add(k).read() == 0 && self.cols[k].0 == typlen
        };
        if let Some(&k) = self.byref[..i].iter().rev().take(TWINS).find(twin) {
            return Ok(Datum::from_u64(at.add(k).read()));
        }
        self.copy_cell(i, d, typlen)
    }

    /// PG's `datumCopy`, or the row before's copy of the same bytes.
    unsafe fn copy_cell(&mut self, i: usize, d: Datum, typlen: i16) -> PgResult<Datum> {
        let p = d.as_u64() as usize as *const u8;
        let size = match typlen {
            -1 if !types_tuple::varatt::varatt_is_external_expanded(p) => {
                types_tuple::varatt::varsize_any(p)
            }
            -2 => {
                let s = core::ffi::CStr::from_ptr(p as *const core::ffi::c_char);
                s.to_bytes().len() + 1
            }
            n if n > 0 => n as usize,
            _ => return execexpr::agg_datum_copy(self.copies.mcx(), d, typlen),
        };
        let bytes = |at: *const u8| core::slice::from_raw_parts(at, size);
        let kept = self.kept[i];
        if kept.size == size && bytes(kept.at) == bytes(p) {
            return Ok(Datum::from_u64(kept.at as u64));
        }
        let dst = self.carve(size, self.nrows)?;
        mcx::copy_short(p, dst, size);
        self.kept[i] = Kept { at: dst, size };
        Ok(Datum::from_u64(dst as u64))
    }
}

#[cfg(test)]
mod tests;
