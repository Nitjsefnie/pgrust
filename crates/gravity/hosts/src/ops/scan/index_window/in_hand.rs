//! An any-AM walk's window ends where the next row needs a support function: past a LIMIT's last row that can raise.
use types_core::Oid;
use types_relscan::IndexScanDescData;

use super::{AmWalk, Cells};

#[inline]
pub fn next_in_hand(
    index_am: Oid,
    scan: Option<&IndexScanDescData<'_>>,
    walk: Option<&AmWalk>,
) -> bool {
    index_am == crate::ops::scan::index_source::BTREE_AM_OID
        || walk.is_none_or(|w| w.queue.first().is_none())
            && scan.is_some_and(indexam::index_next_in_hand)
}

impl Cells<'_> {
    /// The window ends at the rows it has.
    #[inline]
    pub fn close(&mut self) {
        let tids = core::mem::take(&mut self.tids);
        self.tids = &mut tids[..self.row];
    }
}

#[cfg(test)]
mod tests {
    use super::super::IosBatch;
    use super::Cells;

    #[test]
    fn a_window_ends_at_the_row_its_walk_says_is_the_last_in_hand() {
        let mut b = IosBatch::with_byref(vec![0], &[1], None, None); // alloc: Cold
        let mut lanes = [gravity_abi::Lane::NONE; 4];
        for arrays in [true, false] {
            let mut site = gravity_driver::blank_site(lanes.as_mut_ptr());
            let mut w = gravity_driver::Window::over(&mut site);
            (b.sizes.cap, b.sizes.left) = (70, None);
            let mut r = 0u16;
            let mut row = || {
                r += 1;
                (r, r < 5)
            };
            let got = if arrays {
                b.fill_rows(
                    |_, _| {
                        Ok::<_, ()>(
                            Some(row()).map(|(r, more)| (gravity_abi::ScanPos::row(1, 0, r), more)),
                        )
                    },
                    1,
                    &mut w,
                )
            } else {
                let next = |c: &mut Cells<'_>| {
                    let (r, more) = row();
                    c.put(0, 7, false);
                    c.end(0, r);
                    if !more {
                        c.close();
                    }
                    Ok::<_, ()>(true)
                };
                b.fill(next, 1, &mut w)
            };
            let (rows, last, ended) = got.unwrap();
            assert_eq!((rows, last.off, ended), (5, 5, false), "arrays {arrays}");
        }
    }
}
