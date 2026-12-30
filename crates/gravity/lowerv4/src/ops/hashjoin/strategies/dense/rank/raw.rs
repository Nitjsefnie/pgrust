//! rank.rs's unsafe region work (rule R6: a module's unsafe code lives in its raw.rs).
#![allow(unsafe_code)]
use gravity_driver::{Error, Partial, State};

use super::DRANK;
use crate::ops::hashjoin::build::{DIR, END, FORM, LO, LOW, PHASE, RF_BITS, SLOTS, TOP};
use crate::ops::hashjoin::layout;
use crate::ops::hashjoin::raw::{grow_to_exact, live};
use crate::ops::hashjoin::rt::{rd, wr, Rt};
use crate::ops::hashjoin::spill::build::{grow_leader, spilling};

/// The bits of `src`'s records set in the zeroed directory at `at` of `t`; false at the first key that is there already.
///
/// # Safety
/// `t` holds `words(span)` zeroed bytes at `at`, every record of `src` a key of its range (`LO`).
unsafe fn mark(t: &Rt, at: usize, src: &Rt) -> bool {
    let (lo, dir) = (rd::<i64>(t.d, LO), t.d.add(at) as *mut u64);
    (0..src.n).all(|i| {
        let k = (src.key(i) - lo) as usize;
        let (w, m) = (dir.add(2 * (k >> 6)), 1u64 << (k & 63));
        let new = *w & m == 0;
        *w |= m;
        new
    })
}

/// The marked directory's counts, and `t` headed as the form.
///
/// # Safety
/// As `mark`, for every record of the build.
unsafe fn seal(t: &Rt, at: usize, span: usize) {
    let (dir, mut n) = (t.d.add(at) as *mut u64, 0);
    for w in 0..super::words(span) / 16 {
        *dir.add(2 * w + 1) = n;
        n += (*dir.add(2 * w)).count_ones() as u64;
    }
    wr::<u64>(t.d, DIR, at as u64);
    wr::<u64>(t.d, SLOTS, (at + super::words(span)) as u64);
    wr::<u8>(t.d, FORM, DRANK);
}

/// Key `k`'s slot.
///
/// # Safety
/// `t` is sealed, `k` one of its keys.
pub(super) unsafe fn place(t: &Rt, k: i64) -> *mut u8 {
    let o = (k - rd::<i64>(t.d, LO)) as usize;
    let w = t.d.add(rd::<u64>(t.d, DIR) as usize + 16 * (o >> 6));
    let below = (rd::<u64>(w, 0) & ((1u64 << (o & 63)) - 1)).count_ones() as usize;
    t.d.add(
        rd::<u64>(t.d, SLOTS) as usize + (rd::<u64>(w, 8) as usize + below) * (t.rec - 8 * t.words),
    )
}

/// Record `i` of `src`, its images settled, into its key's slot of `t`.
///
/// # Safety
/// As `place`; no other thread puts this record.
pub(crate) unsafe fn put(t: &Rt, src: &Rt, i: usize) {
    fill(t, src, i);
}

/// `put` of a worker's record whose images end at `end` in `t` (raw.rs `settle`, in the slot).
///
/// # Safety
/// As `put`.
pub(crate) unsafe fn put_copied(t: &Rt, src: &Rt, i: usize, end: usize) {
    let s = fill(t, src, i);
    for c in (0..t.pay).filter(|&c| rd::<u16>(t.d, layout::desc_at(c)) != 0) {
        let at = s.add(8 * (1 + c));
        wr::<u64>(at, 0, (end as u64).wrapping_sub(rd::<u64>(at, 0)));
    }
}

unsafe fn fill(t: &Rt, src: &Rt, i: usize) -> *mut u8 {
    let s = place(t, src.key(i));
    core::ptr::copy_nonoverlapping(src.link(i) as *const u8, s, t.rec - 8 * t.words);
    wr::<u64>(s, 0, rd::<u64>(s, 0) & !LOW);
    s
}

/// A partitioned merge's leader (raw.rs `prepare_parts`: headed, `N` and the range over every record, `own` of them its
/// own) grown for the form and `images` bytes, every key marked, laid out before the jobs put the records; false, the
/// caller lays KeyHash, where the form does not pay or a key comes twice.
///
/// # Safety
/// The leader is the caller's alone; the partials are this build's regions, read only.
pub(crate) unsafe fn prepare(
    leader: &mut State<'_>,
    partials: &[Partial<'_>],
    own: usize,
    images: usize,
) -> gravity_driver::Result<bool> {
    let (d, len) = (leader.bytes.as_mut_ptr(), leader.bytes.len());
    let t = Rt::of(d, len);
    let srec = t.rec - 8 * t.words;
    let Some(span) =
        super::super::span_of(d, t.n).filter(|&sp| !t.marks && super::pays(t.n, sp, srec))
    else {
        return Ok(false);
    };
    let at = (t.base + own * t.rec).next_multiple_of(64);
    let bytes = at + super::need(t.n, span, srec) + images;
    if !live(partials).any(|s| spilling(s)) {
        grow_to_exact(leader, bytes, t.n as u64)?;
    } else if !grow_leader(leader, bytes, true, Some(t.n as u64))? {
        return Err(Error::Unsupported(gravity_abi::status::UNSUPPORTED_SHAPE));
    }
    let (d, len) = (leader.bytes.as_mut_ptr(), leader.bytes.len());
    let t = Rt::of(d, len);
    core::ptr::write_bytes(d.add(at), 0, super::words(span));
    if !mark(
        &t,
        at,
        &Rt {
            n: own,
            ..Rt::of(d, len)
        },
    ) || !live(partials).all(|s| mark(&t, at, &Rt::of(s, 0)))
    {
        return Ok(false);
    }
    wr::<u64>(d, TOP, rd::<u64>(d, END) - images as u64);
    t.room(at, super::need(t.n, span, srec))?;
    seal(&t, at, span);
    wr::<u8>(d, RF_BITS, 0);
    wr::<u8>(d, PHASE, 2);
    Ok(true)
}

/// The serial lay-out past `t`'s settled records: false, nothing kept of it, when a key comes twice.
///
/// # Safety
/// `t` is a build region with every record in and `need` bytes free at its directory.
pub(crate) unsafe fn lay(t: &Rt, span: usize) -> bool {
    let at = t.dir();
    core::ptr::write_bytes(t.d.add(at), 0, super::words(span));
    if !mark(t, at, t) {
        return false;
    }
    seal(t, at, span);
    (0..t.n).for_each(|i| put(t, t, i));
    true
}
