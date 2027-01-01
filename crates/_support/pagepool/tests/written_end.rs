//! A lazy span given back counts as warm to the last superpage written.
#![cfg(target_os = "linux")]

mod common;
use common::*;
use pagepool::*;

fn given(written: usize, end: bool) -> usize {
    let mut s = span(64 * MIB, Hint::new(Class::Task, Tag::REGION)).expect("a lazy span");
    let at = s.as_ptr();
    // SAFETY: ours, committed.
    unsafe {
        commit_to(&mut s, 64 * MIB);
        at.write_bytes(0xab, written);
        if end {
            at.add(64 * MIB - 4096).write_bytes(0xab, 4096);
        }
        let all = core::slice::from_raw_parts(at, 64 * MIB);
        assert!(
            all.iter().any(|&x| x != 0) == (written > 0 || end),
            "a read of all of it"
        );
        give_span(s);
    }
    at as usize
}

#[test]
fn a_given_span_is_warm_as_far_as_it_was_written() {
    init_with(|c| c.lazy_cap = 16 * MIB);
    if residency_seam(stats as *const () as usize / 4096 * 4096, 4096, false)
        .is_none_or(|(.., scanned)| !scanned)
    {
        eprintln!("SKIP: no PAGEMAP_SCAN here");
        return;
    }
    let s0 = stats();
    let at = given(100 << 10, false);
    let s1 = stats();
    assert_eq!(
        (
            s1.lazy_committed - s0.lazy_committed,
            s1.claimed - s0.claimed
        ),
        (SUPER, SUPER),
        "one superpage of it"
    );
    assert_eq!(
        s1.in_use[Tag::REGION.0 as usize],
        s0.in_use[Tag::REGION.0 as usize]
    );
    assert_eq!(
        (serve_cap_now(), lazy_pass_now()),
        (0, 0),
        "nothing past the cap"
    );

    let b = span(
        64 * MIB,
        Hint::new(Class::Task, Tag::REGION).zero(Zero::Dense),
    )
    .expect("the warm span");
    assert_eq!(
        (b.as_ptr() as usize, b.committed()),
        (at, SUPER),
        "its written pages come back with it"
    );
    // SAFETY: ours.
    assert!(
        unsafe { core::slice::from_raw_parts(b.as_ptr(), 64 * MIB) }
            .iter()
            .all(|&x| x == 0),
        "nothing of its last owner"
    );
    // SAFETY: ours.
    unsafe { give_span(b) };

    let to_the_end = given(0, true);
    assert_eq!(to_the_end, at);
    assert_eq!(
        stats().lazy_committed - s0.lazy_committed,
        64 * MIB,
        "its last page written: warm whole"
    );
    purge_now(usize::MAX >> 1, None);
    given(0, false);
    assert_eq!(
        stats().lazy_committed,
        s0.lazy_committed,
        "never written: nothing of it"
    );
    flush_shelf();
    balanced();
}
