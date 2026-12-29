//! The bound a walked top's run proves (D508): `run_bound`, and the merge of a top at width 1, which is that bound alone.
use gravity_abi::breaker::{SORTRUN_HDR, TABLE_SORT};
use gravity_driver::{Merge, Partial, Result, State};
use gravity_kernels::ops::sort::entries::RUN_CUT;

use super::super::Live;
use super::raw;

/// The walk key of the run's `n`-th smallest key-0 pair `[flags, word]` (flags 1 a value, its integer image `word ^ 1 << 63`;
/// 0 a NULL placed first, bounding at `i64::MIN`; 2 a NULL placed last, no bound). A cut run (`RUN_CUT`) holds it in row
/// `n - 1`, unless rows stored after the cut lie under it; any other run is read whole. Only between its worker's claims.
pub(crate) fn run_bound(p: &[u8], n: usize) -> Option<i64> {
    if n == 0 || p.len() < SORTRUN_HDR {
        return None;
    }
    let r = raw::run_at(p);
    let len = r.len as usize;
    if r.kind != TABLE_SORT
        || len < n
        || SORTRUN_HDR + len * r.row_bytes as usize > p.len()
        || r.row_bytes < 16
    {
        return None;
    }
    let pair = |i: usize| raw::row_pair(r, i);
    let image = |[flags, word]: [u64; 2]| match flags {
        0 => Some(i64::MIN),
        1 => Some((word ^ 1 << 63) as i64),
        _ => None,
    };
    if r.pad[2] & RUN_CUT != 0 {
        let cut = pair(n - 1);
        // rows past the cut's ordered first n that lie under its row n - 1
        let m = (n..len).filter(|&i| pair(i) < cut).count();
        if m == 0 {
            return image(cut);
        }
        // the n-th smallest of both: the (m + 1)-th largest of those m and the cut's last m + 1
        let mut c: Vec<[u64; 2]> = (n.saturating_sub(m + 1)..n)
            .map(pair)
            .chain((n..len).map(pair).filter(|p| *p < cut))
            .collect(); // alloc: Exec
        let k = c.len() - (m + 1);
        return image(*c.select_nth_unstable(k).1);
    }
    let mut top = std::collections::BinaryHeap::with_capacity(n); // alloc: Exec
    for v in (0..len).filter_map(|i| image(pair(i))) {
        if top.len() < n {
            top.push(v);
        } else if top.peek().is_some_and(|&m| v < m) {
            top.pop();
            top.push(v);
        }
    }
    (top.len() == n).then(|| top.peek().copied()).flatten()
}

/// A walked top at width 1 (D508): the bound alone; the run stays the leader's, as the runner's `ROWS` leaves it.
pub(crate) struct WalkBound {
    pub(crate) pipeline: usize,
    pub(crate) n: usize,
}

impl Live for WalkBound {
    fn answers(&self) -> u16 {
        crate::ops::ask::MERGE
    }

    fn merge_for(&self, pipeline: usize) -> Option<&dyn Merge> {
        (pipeline == self.pipeline).then_some(self as &dyn Merge)
    }
}

impl Merge for WalkBound {
    fn merge_into(&self, _leader: &mut State<'_>, _partial: Partial<'_>) -> Result<()> {
        Ok(())
    }
    fn bound(&self, partial: Partial<'_>) -> Option<i64> {
        run_bound(partial.bytes, self.n)
    }
}

#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use super::*;
    use gravity_abi::breaker::SortRun;

    #[test]
    fn run_bound_reads_row_n_minus_1_of_a_cut_run() {
        let mut buf = vec![0u64; (SORTRUN_HDR + 8 * 16) / 8]; // alloc: Cold
        let r = buf.as_mut_ptr() as *mut SortRun;
        let rows: [[u64; 2]; 4] = [
            [1, (-7i64 ^ i64::MIN) as u64],
            [1, (-3i64 ^ i64::MIN) as u64],
            [2, 0],
            [1, (40i64 ^ i64::MIN) as u64],
        ];
        unsafe {
            *r = SortRun {
                cap: 8,
                len: 4,
                row_bytes: 16,
                pad: [0; 3],
                kind: TABLE_SORT,
            };
            for (i, w) in rows.iter().enumerate() {
                ((*r).row(i) as *mut [u64; 2]).write_unaligned(*w);
            }
        }
        let bytes = |b: &Vec<u64>| {
            unsafe { core::slice::from_raw_parts(b.as_ptr() as *const u8, b.len() * 8) }.to_vec()
        }; // alloc: Cold
        assert_eq!(
            run_bound(&bytes(&buf), 2),
            Some(-3),
            "no cut (D538): the 2nd smallest value, read in place"
        );
        unsafe { (*r).pad[2] = RUN_CUT };
        let b = bytes(&buf);
        assert_eq!(
            (run_bound(&b, 1), run_bound(&b, 2), run_bound(&b, 4)),
            (Some(-7), Some(-3), Some(40))
        );
        assert_eq!(
            (run_bound(&b, 5), run_bound(&b, 0)),
            (None, None),
            "fewer rows, no n"
        );
        assert_eq!(
            run_bound(&b, 3),
            Some(40),
            "WC-01: a NULL row n-1, a value stored after the cut: the 3rd smallest of both"
        );
        unsafe { (*r).len = 3 };
        assert_eq!(
            run_bound(&bytes(&buf), 3),
            None,
            "a NULL row n-1, nothing stored after the cut"
        );
    }

    #[test]
    fn a_cut_run_with_rows_stored_after_bounds_at_the_nth_of_both() {
        let mut buf = vec![0u64; (SORTRUN_HDR + 16 * 16) / 8]; // alloc: Cold
        let r = buf.as_mut_ptr() as *mut SortRun;
        let img = |v: i64| (v ^ i64::MIN) as u64;
        let vals: [i64; 8] = [1, 5, 9, 12, 3, 7, 20, 2];
        unsafe {
            *r = SortRun {
                cap: 16,
                len: 8,
                row_bytes: 16,
                pad: [0, 0, RUN_CUT],
                kind: TABLE_SORT,
            };
            for (i, v) in vals.iter().enumerate() {
                ((*r).row(i) as *mut [u64; 2]).write_unaligned([1, img(*v)]);
            }
        }
        let b = unsafe { core::slice::from_raw_parts(buf.as_ptr() as *const u8, buf.len() * 8) }
            .to_vec(); // alloc: Cold
        assert_eq!(
            (run_bound(&b, 4), run_bound(&b, 2), run_bound(&b, 1)),
            (Some(5), Some(2), Some(1))
        );
        let vals: [i64; 7] = [1, 4, 6, 8, 10, 30, 7];
        unsafe {
            (*r).len = 7;
            for (i, v) in vals.iter().enumerate() {
                ((*r).row(i) as *mut [u64; 2]).write_unaligned([1, img(*v)]);
            }
        }
        let b = unsafe { core::slice::from_raw_parts(buf.as_ptr() as *const u8, buf.len() * 8) }
            .to_vec(); // alloc: Cold
        assert_eq!(run_bound(&b, 6), Some(10));
    }

    #[test]
    fn run_bound_selects_the_nth_value_of_an_uncut_run() {
        let mut buf = vec![0u64; (SORTRUN_HDR + 8 * 16) / 8]; // alloc: Cold
        let r = buf.as_mut_ptr() as *mut SortRun;
        let img = |v: i64| (v ^ i64::MIN) as u64;
        let rows: [[u64; 2]; 5] = [
            [1, img(40)],
            [2, 0],
            [1, img(-7)],
            [1, img(12)],
            [1, img(-7)],
        ];
        unsafe {
            *r = SortRun {
                cap: 8,
                len: 5,
                row_bytes: 16,
                pad: [0; 3],
                kind: TABLE_SORT,
            };
            for (i, w) in rows.iter().enumerate() {
                ((*r).row(i) as *mut [u64; 2]).write_unaligned(*w);
            }
        }
        let b = unsafe { core::slice::from_raw_parts(buf.as_ptr() as *const u8, buf.len() * 8) }
            .to_vec(); // alloc: Cold
        assert_eq!(
            (
                run_bound(&b, 1),
                run_bound(&b, 2),
                run_bound(&b, 3),
                run_bound(&b, 4)
            ),
            (Some(-7), Some(-7), Some(12), Some(40))
        );
        assert_eq!(run_bound(&b, 5), None, "four values, the fifth row a NULL");
    }

    #[test]
    fn a_nulls_first_null_bounds_at_the_lowest_key() {
        let mut buf = vec![0u64; (SORTRUN_HDR + 8 * 16) / 8]; // alloc: Cold
        let r = buf.as_mut_ptr() as *mut SortRun;
        let img = |v: i64| (v ^ i64::MIN) as u64;
        let rows: [[u64; 2]; 4] = [[0, 0], [0, 0], [1, img(5)], [1, img(9)]];
        unsafe {
            *r = SortRun {
                cap: 8,
                len: 4,
                row_bytes: 16,
                pad: [0; 3],
                kind: TABLE_SORT,
            };
            for (i, w) in rows.iter().enumerate() {
                ((*r).row(i) as *mut [u64; 2]).write_unaligned(*w);
            }
        }
        let bytes = |b: &Vec<u64>| {
            unsafe { core::slice::from_raw_parts(b.as_ptr() as *const u8, b.len() * 8) }.to_vec()
        }; // alloc: Cold
        let b = bytes(&buf);
        assert_eq!(
            (
                run_bound(&b, 1),
                run_bound(&b, 2),
                run_bound(&b, 3),
                run_bound(&b, 4)
            ),
            (Some(i64::MIN), Some(i64::MIN), Some(5), Some(9)),
            "uncut: the NULLs first"
        );
        unsafe { (*r).pad[2] = RUN_CUT };
        let b = bytes(&buf);
        assert_eq!(
            (run_bound(&b, 2), run_bound(&b, 3), run_bound(&b, 5)),
            (Some(i64::MIN), Some(5), None),
            "cut: row n-1, a NULL first then a value"
        );
    }
}
