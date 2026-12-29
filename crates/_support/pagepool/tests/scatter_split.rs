//! A superpage of two mappings cannot move.
#![cfg(target_os = "linux")]

mod common;
use common::*;
use pagepool::*;

fn back(s: Span) {
    // SAFETY: ours, not used again
    unsafe { give_span(s) };
}

#[test]
fn a_refused_move_leaves_its_target_mapped() {
    setup();
    let h = Hint::new(Class::Task, Tag::OTHER);
    let ones: Vec<_> = (0..8)
        .map(|_| span(SUPER, h).expect("a superpage"))
        .collect();
    let mut kept = Vec::new();
    for (k, s) in ones.into_iter().enumerate() {
        let at = s.as_ptr() as usize;
        touch(at, SUPER);
        if k % 2 == 0 {
            let half = at as *mut libc::c_void;
            // SAFETY: advice over our own superpage
            let rc = unsafe { libc::madvise(half, SUPER / 2, libc::MADV_DONTDUMP) };
            assert_eq!(rc, 0);
            back(s);
        } else {
            kept.push(s);
        }
    }
    let m0 = moved_in();
    let s = span(4 * SUPER, h).expect("a pool span");
    assert_eq!(moved_in(), m0, "no superpage of two mappings moves");
    touch(s.as_ptr() as usize, s.len()); // unmapped: a crash
    back(s);
    kept.into_iter().for_each(back);
    balanced();
}
