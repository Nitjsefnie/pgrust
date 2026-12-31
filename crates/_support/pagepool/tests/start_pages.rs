//! A large pool's start writes no entry of its superpage table: 64 GiB of address space have a MiB of them.
#![cfg(target_os = "linux")]

mod common;
use common::{balanced, init_with, minflt, touch, MIB};
use pagepool::{give_span, span, Class, Hint, Tag};

#[test]
fn a_start_leaves_the_superpage_table_unwritten() {
    let before = minflt();
    init_with(|c| c.va = 64 << 30);
    let start = minflt() - before;
    assert!(
        start < 100,
        "the start of the pool faulted {start} pages in"
    );
    // taken cold, given back and taken warm, they count as before
    for _ in 0..2 {
        let spans: Vec<_> = (0..8)
            .map(|_| span(6 * MIB, Hint::new(Class::Task, Tag::OTHER)).unwrap())
            .collect();
        for s in spans {
            touch(s.as_ptr() as usize, s.len());
            // SAFETY: taken above, not used again.
            unsafe { give_span(s) };
        }
        balanced();
    }
}
