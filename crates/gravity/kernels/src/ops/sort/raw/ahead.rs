//! The emit's merge over one reader of every put run (`SPILL_RUN_AHEAD`), its rows merged by the pool's threads.
use core::cmp::Ordering;

use gravity_abi::ahead::{More, Rows, RunsAhead};
use gravity_abi::program::SPILL_RUN_AHEAD;
use gravity_abi::status::ERROR;
use gravity_abi::Ctx;

use super::rowsort::{tbl_shape, var_shape, RowCmp};
use super::runmerge::{open_slices, spill};
use crate::ops::sort::rowsort::{CMP_ERR, ROWCMP_KEYS, SORT_TBL_HDR};
use crate::ops::sort::runmerge::Cmp;

/// The merge laid over the reader, or by `each` over a reader a run: where the driver has no parts to merge, or the order
/// is one the pool's threads cannot take (a comparator called through fmgr, one that may not be total).
/// # Safety
/// As `runmerge::open_by`'s.
pub(super) unsafe fn open_or(
    ctx: *mut Ctx,
    own: *mut u8,
    usable: usize,
    tbl: *const u32,
    stream: u64,
    cmp: Cmp<'_>,
    each: impl FnOnce() -> Result<bool, i64>,
) -> Result<bool, i64> {
    let rc = RowCmp::of(tbl);
    if (*ctx).width != 1 || !(1..=ROWCMP_KEYS).contains(&rc.keys()) || rc.hosted != 0 || !rc.total()
    {
        return each();
    }
    let (rec, nkey, _, _) = tbl_shape(tbl);
    let var = var_shape(tbl);
    let end = match &var {
        Some(v) => v.keys.add(nkey),
        None => tbl.add(SORT_TBL_HDR + 3 * *tbl.add(3) as usize),
    };
    let ask = RunsAhead {
        stream,
        tbl,
        words: end.offset_from(tbl) as usize,
        cmp: order,
        merge,
    };
    let h = match spill(ctx, SPILL_RUN_AHEAD, &ask as *const RunsAhead as i64) {
        h if h < 0 => return Err(ERROR),
        0 => return each(),
        h => h - 1,
    };
    let var = var.map(|v| v.rec_off as u16);
    open_slices(
        ctx,
        own,
        usable,
        rec,
        if var.is_some() { 0 } else { nkey as u16 },
        var,
        1,
        &|_| h,
        cmp,
    )
}

unsafe fn order(tbl: *const u32, a: *const u8, b: *const u8) -> Ordering {
    RowCmp::of(tbl).cmp(a, b)
}

/// `RunsAhead::merge` by a tree of losers over the sources' heads.
unsafe fn merge(tbl: *const u32, srcs: &mut [Rows], mut out: *mut u8, more: &mut More<'_>) -> bool {
    let (rc, rb, k) = (RowCmp::of(tbl), tbl_shape(tbl).0, srcs.len());
    let rec_off = var_shape(tbl).map(|v| v.rec_off);
    if k < 2 {
        let mut rows = srcs.first().copied();
        while let Some((a, end)) = rows {
            let n = end.offset_from(a) as usize;
            core::ptr::copy_nonoverlapping(a, out, n);
            out = out.add(n);
            rows = more(0);
        }
        return true;
    }
    CMP_ERR.with(|c| c.set(false));
    let head = |s: &Rows| {
        if s.0 < s.1 {
            rc.lead(s.0)
        } else {
            [u64::MAX; 4]
        }
    };
    let mut heads: Vec<[u64; 4]> = srcs.iter().map(head).collect(); // alloc: Exec
    let less = |srcs: &[Rows], heads: &[[u64; 4]], a: usize, b: usize| match heads[a].cmp(&heads[b])
    {
        Ordering::Equal => match (srcs[a].0 < srcs[a].1, srcs[b].0 < srcs[b].1) {
            (true, true) => rc.cmp(srcs[a].0, srcs[b].0).then(a.cmp(&b)).is_lt(),
            (x, y) => (!x, a) < (!y, b),
        },
        o => o.is_lt(),
    };
    let mut tree = vec![usize::MAX; k]; // alloc: Exec
    for leaf in 0..k {
        let (mut cur, mut node) = (leaf, (leaf + k) / 2);
        while node > 0 && tree[node] != usize::MAX {
            if less(srcs, &heads, tree[node], cur) {
                core::mem::swap(&mut tree[node], &mut cur);
            }
            node /= 2;
        }
        tree[node] = cur;
    }
    loop {
        let w = tree[0];
        let row = srcs[w].0;
        if row >= srcs[w].1 {
            return !CMP_ERR.with(|c| c.get());
        }
        let n = rec_off.map_or(rb, |o| (row.add(o) as *const u32).read_unaligned() as usize);
        core::ptr::copy_nonoverlapping(row, out, n);
        out = out.add(n);
        srcs[w].0 = row.add(n);
        if srcs[w].0 >= srcs[w].1 {
            srcs[w] = more(w).unwrap_or(srcs[w]);
        }
        heads[w] = head(&srcs[w]);
        let (mut cur, mut node) = (w, (w + k) / 2);
        while node > 0 {
            if less(srcs, &heads, tree[node], cur) {
                core::mem::swap(&mut tree[node], &mut cur);
            }
            node /= 2;
        }
        tree[0] = cur;
    }
}
