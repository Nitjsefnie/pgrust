//! What nobody reads of a spilled build once its probe has ended.
use core::ops::Range;

use gravity_decompose::graph::Source;

use crate::graph::Gx;
use crate::ops::hashjoin::build::END;
use crate::ops::hashjoin::layout;
use crate::ops::hashjoin::raw::tail;
use crate::ops::hashjoin::rt::rd;

pub(crate) const READ_AGAIN: u64 = 1 << 11;

/// 0 where one pipeline alone reads the build in `slot`, once.
pub(crate) fn read_again(gx: &Gx<'_, '_>, slot: u8) -> u64 {
    let of = |s: &Source<'_>| matches!(s, Source::Breaker { slot: s } if *s == slot);
    let reads = gx
        .pipelines()
        .iter()
        .map(|p| p.desc.consumes.iter().filter(|s| **s == slot).count() + of(&p.source) as usize);
    match reads.sum::<usize>() == 1 && gx.graph.reruns.is_empty() && gx.graph.held.is_empty() {
        true => 0,
        false => READ_AGAIN,
    }
}

/// One claim's, `lo` = 0; none with images: rows handed on point there.
/// # Safety
/// `d` is a laid-out build.
pub(crate) unsafe fn spent(d: *const u8, arg: u64, lo: u64) -> Range<usize> {
    match arg & READ_AGAIN == 0 && lo == 0 && tail(d) == 0 {
        true => layout::base(layout::pay_of(d))..rd::<u64>(d, END) as usize,
        false => 0..0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::hashjoin::build::{HDR, TOP};
    use crate::ops::hashjoin::rt::wr;

    #[test]
    fn one_claim_gives_a_build_without_images_that_is_not_read_again() {
        let mut buf = vec![0u64; HDR / 8 + 1];
        let d = buf.as_mut_ptr() as *mut u8;
        // SAFETY: `buf` covers the header.
        unsafe {
            layout::set_pay(d, 2);
            wr::<u64>(d, TOP, 1 << 20);
            wr::<u64>(d, END, 1 << 20);
            assert_eq!(spent(d, 3, 0), HDR..1 << 20);
            assert!(spent(d, 3, 4).is_empty(), "another owner's claim");
            assert!(spent(d, 3 | READ_AGAIN, 0).is_empty());
            wr::<u64>(d, TOP, (1 << 20) - 8);
            assert!(spent(d, 3, 0).is_empty(), "an image");
        }
    }
}
