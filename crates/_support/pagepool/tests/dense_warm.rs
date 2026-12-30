//! A zeroed superpage whose taker writes all of it (`Zero::Dense`) is a free written one, zeroed, before a new one is
//! claimed: a statement that takes and gives 2 MiB regions in turn holds one, not each until the purger comes.

mod common;
use common::*;
use pagepool::*;

#[test]
fn a_dense_take_reuses_a_written_superpage() {
    setup();
    let dense = Hint::new(Class::Task, Tag::REGION).zero(Zero::Dense);
    let claimed = |ask: usize| {
        let s = span(ask, dense).expect("a region");
        // SAFETY: the span we hold, given once.
        unsafe {
            assert!(
                core::slice::from_raw_parts(s.as_ptr(), s.len())
                    .iter()
                    .all(|&b| b == 0),
                "zeroed"
            );
            core::ptr::write_bytes(s.as_ptr(), 0xab, s.len());
            give_span(s);
        }
        stats().claimed
    };
    let first = claimed(SUPER - 64);
    for _ in 0..40 {
        assert_eq!(
            claimed(SUPER - 64),
            first,
            "forty regions in turn are one superpage"
        );
    }
}
