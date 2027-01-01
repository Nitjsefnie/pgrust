//! Texts a hash build's rows repeat, kept once: from `SHARE_MIN` records on, a stored row's payloads are looked up in a
//! cache of the region's images (abi `T1::img_find`), which lies among them and moves with them, by distances from `END`. A
//! column whose texts do not repeat is left out after `T1_SHARE_TRIAL` copies; a region that spills stops sharing.
#![allow(unsafe_code)]
use gravity_abi::breaker::{T1, T1_DEDUPE_WORDS, T1_SHARE_TRIAL};
use gravity_ir::builder::FunctionBuilder;
use gravity_ir::{HostFlags, IntCond, Type, Value};

use crate::ops::hashjoin::build::{END, TOP};
use crate::ops::hashjoin::rt::{rd, wr, Rt};
use crate::ops::hashjoin::spill::raw::region::image;

/// u32 the records from which texts are shared (`OFF`: never again), u32 the cache's place (0: none).
pub(crate) const SHARE: usize = 72;
const CACHE: usize = SHARE + 4;
pub(crate) const OFF: u32 = u32::MAX;
pub(crate) const SHARE_MIN: u32 = 8192;
const COLS: usize = 32;
/// Behind the cache: a bit per column left out, its images found and copied.
const LEFT: usize = T1_DEDUPE_WORDS;
const COUNTS: usize = LEFT + 1;
const BYTES: usize = 8 * (COUNTS + 2 * COLS);

pub(crate) unsafe fn stop(r: *mut u8) {
    wr::<u32>(r, SHARE, OFF);
    wr::<u32>(r, CACHE, 0);
}

pub(crate) fn init(b: &mut FunctionBuilder<'_>, r: Value) {
    let least = b.iconst(Type::I64, SHARE_MIN as i64);
    b.store(r, SHARE as i32, least);
}

/// `texts`: some payload is an image in column order (no side image).
pub(crate) fn emit(b: &mut FunctionBuilder<'_>, r: Value, n: Value, top0: Value, texts: bool) {
    if !texts {
        return;
    }
    let least = b.load_zext(Type::I32, r, SHARE as i32);
    let on = b.icmp(IntCond::Uge, n, least);
    let (l_share, l_on) = (b.create_block(&[]), b.create_block(&[]));
    b.cond_br(on, (l_share, &[]), (l_on, &[]));
    b.switch_to(l_share);
    let flags = HostFlags {
        touches_memory: true,
        ..HostFlags::default()
    };
    let h = b.declare_host_once(
        "build_share_row",
        &[Type::Ptr, Type::I64, Type::I64],
        Some(Type::I64),
        gravity_abi::host_words!(share_row(r, n, top0)),
        flags,
    );
    b.call_host(h, &[r, n, top0], Some(Type::I64));
    b.br(l_on, &[]);
    b.switch_to(l_on);
}

/// The images of the kept records (place, room, record, column), from the highest down, slide up to `end`, a shared one
/// once.
pub(crate) unsafe fn pack(t: &Rt, end: usize, images: &[(usize, usize, usize, usize)]) -> usize {
    let (mut top, mut last) = (end, usize::MAX);
    for &(off, l8, i, c) in images {
        if off != last {
            (top, last) = (top - l8, off);
            core::ptr::copy(t.d.add(off), t.d.add(top), l8);
        }
        wr::<u64>(t.rec(i), 8 * (t.words + 1 + c), (end - top) as u64);
    }
    top
}

gravity_abi::host! {
    /// Record `n` of `r`, its images from `top0` down in column order, takes the region's images of the same bytes; those left
    /// move up. The first call with room lays the cache.
    pub(crate) unsafe fn share_row(r: *mut u8, n: u64, top0: u64) -> i64 {
        let (t, end, n) = (Rt::of(r, usize::MAX), rd::<u64>(r, END) as usize, n as usize);
        let dist = rd::<u32>(r, CACHE) as usize;
        if dist == 0 {
            let top = rd::<u64>(r, TOP) as usize;
            if t.pay != 0 && t.base + (n + 1) * t.rec + BYTES <= top {
                core::ptr::write_bytes(r.add(top - BYTES), 0, BYTES);
                wr::<u32>(r, CACHE, (end - top + BYTES) as u32);
                wr::<u64>(r, TOP, (top - BYTES) as u64);
            }
            return 0;
        }
        let c = r.add(end - dist) as *mut u64;
        let (mut at, mut all) = (top0 as usize, true);
        for col in 0..t.pay {
            let Some((off, len)) = image(&t, n, col) else { continue };
            let word = t.rec(n).add(8 * (t.words + 1 + col)) as *mut u64;
            let mut entry = None;
            if col < COLS && *c.add(LEFT) >> col & 1 == 0 {
                all = false;
                let bytes = core::slice::from_raw_parts(r.add(off), len);
                let same = |q: *const u8| core::slice::from_raw_parts(r.add(end - q as usize), len) == bytes;
                match T1::img_find(c, T1::img_hash(0, bytes), len, same) {
                    Ok(q) => {
                        *word = q as usize as u64;
                        *c.add(COUNTS + 2 * col) += 1;
                        continue;
                    }
                    Err(e) => entry = Some(e),
                }
            }
            at -= len.next_multiple_of(8);
            if at != off {
                core::ptr::copy(r.add(off), r.add(at), len);
                *word = (end - at) as u64;
            }
            let Some(e) = entry else { continue };
            T1::img_note(c, e, (end - at) as *const u8, len);
            let (found, copied) = (c.add(COUNTS + 2 * col), c.add(COUNTS + 2 * col + 1));
            *copied += 1;
            if *copied >= T1_SHARE_TRIAL {
                if 8 * *found < *copied {
                    *c.add(LEFT) |= 1 << col;
                }
                (*found, *copied) = (0, 0);
            }
        }
        wr::<u64>(r, TOP, at as u64);
        if all && at != top0 as usize {
            stop(r);
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::hashjoin::build::{HDR, N};
    use crate::ops::hashjoin::spill::build::tests::{records, region};
    use crate::ops::hashjoin::spill::build::{wider, BITS};
    use crate::ops::hashjoin::spill::raw::region::scatter;

    #[test]
    fn repeated_texts_of_a_build_are_kept_once_and_survive_a_scatter() {
        let (len, rows) = (4 << 20, 20_000usize);
        let build = |text: &dyn Fn(usize) -> String| {
            let mut r = region(&[], len);
            let d = r.as_mut_ptr() as *mut u8;
            // SAFETY: `d` is `region`'s region of `len` bytes, which the rows below do not fill.
            unsafe {
                for i in 0..rows {
                    let (text, top0) = (text(i), rd::<u64>(d, TOP) as usize);
                    let n = 4 + text.len();
                    let top = top0 - n.next_multiple_of(8);
                    wr::<u32>(d, top, (n as u32) << 2);
                    core::ptr::copy_nonoverlapping(text.as_ptr(), d.add(top + 4), text.len());
                    let rec = d.add(HDR + 24 * i);
                    assert!(HDR + 24 * (i + 1) <= top, "the region has room");
                    wr::<i64>(rec, 0, i as i64);
                    wr::<u64>(rec, 8, 0);
                    wr::<u64>(rec, 16, (len - top) as u64);
                    wr::<u64>(d, TOP, top as u64);
                    share_row(d, i as u64, top0 as u64);
                    wr::<u64>(d, N, i as u64 + 1);
                }
            }
            r
        };
        let few = |i: usize| ["a nation's name", "another one", "x"][i % 3].to_string();
        let own = |i: usize| format!("row {i}");
        // SAFETY: as above.
        unsafe {
            let mut r = build(&own);
            let d = r.as_mut_ptr() as *mut u8;
            assert_eq!(
                rd::<u32>(d, SHARE),
                OFF,
                "texts that do not repeat are looked up no more"
            );
            assert!(records(d)
                .iter()
                .enumerate()
                .all(|(i, x)| *x == (i as i64, own(i))));
            let mut r = build(&few);
            let d = r.as_mut_ptr() as *mut u8;
            let held = len - rd::<u64>(d, TOP) as usize;
            assert!(
                held < 48 << 10,
                "{held} bytes of images: the cache, the first row's text and three more"
            );
            let before = records(d);
            assert!(before
                .iter()
                .enumerate()
                .all(|(i, x)| *x == (i as i64, few(i))));
            let a =
                gravity_fn::arena::OpArena::scratch_of(None, gravity_fn::arena::Kind::HashBuild);
            let mask = wider(0, BITS) & 0x5555_5555_5555_5554;
            let mut gone = 0;
            let kept = scatter(&a, d, len, rows, mask, BITS, &mut |_, _| {
                gone += 1;
                Ok(())
            })
            .unwrap();
            assert_eq!((kept + gone, rd::<u32>(d, SHARE)), (rows, OFF));
            assert!(
                gone > 0 && records(d).iter().all(|(k, text)| *text == few(*k as usize)),
                "the kept rows' texts intact"
            );
            assert!(
                len - (rd::<u64>(d, TOP) as usize) < 256,
                "three texts are left, the cache is gone"
            );
        }
    }
}
