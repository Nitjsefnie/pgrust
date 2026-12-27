//! `region_base`: a span's first bytes lie on base pages and huge pages follow them, as it is taken, grown, and given back in
//! part; blocks on base pages (`blocks_on_base_pages`), as on a host that gives huge pages unasked.
#![cfg(target_os = "linux")]

mod common;
use common::*;
use pagepool::*;

fn flag(p: usize, want: &str) -> bool {
    let maps = std::fs::read_to_string("/proc/self/smaps").unwrap();
    let mut inside = false;
    for l in maps.lines() {
        let range = l.split_once(' ').and_then(|(r, _)| r.split_once('-'));
        if let Some((Ok(lo), Ok(hi))) = range.map(|(lo, hi)| (usize::from_str_radix(lo, 16), usize::from_str_radix(hi, 16))) {
            inside = lo <= p && p < hi;
        } else if let Some(f) = l.strip_prefix("VmFlags:").filter(|_| inside) {
            return f.split_whitespace().any(|f| f == want);
        }
    }
    panic!("no mapping holds {p:#x}")
}

const LEAD: usize = 2 * SUPER;

/// Of the superpages `at..`, which are kept off huge pages.
fn base(at: usize, n: usize) -> Vec<bool> {
    (0..n).map(|i| flag(at + i * SUPER, "nh")).collect()
}

#[test]
fn a_span_begins_on_base_pages() {
    let h = Hint::new(Class::Task, Tag::REGION);
    init_with(|c| c.region_base = LEAD);
    assert!(blocks_on_base_pages());
    let mut r = span(32 << 20, h).expect("a region");
    let at = r.as_ptr() as usize;
    assert_eq!(base(at, 4), [true, true, false, false], "a region");
    // SAFETY: the region we hold: committed, written, its first four superpages dead, then given once.
    unsafe {
        assert!(grow_span(&mut r, 64 << 20), "grown");
        let at = r.as_ptr() as usize;
        assert_eq!(base(at, 4), [true, true, false, false], "grown, moved or not");
        assert_eq!(base(at + (32 << 20), 2), [false, false], "what it grew by");
        commit_to(&mut r, 4 * SUPER);
        (at as *mut u8).write_bytes(7, 4 * SUPER);
        assert_eq!(give_back_any(at, 4 * SUPER, true), 0);
        assert_eq!((resident(at, 4 * SUPER), base(at, 4)), (0, vec![true, true, false, false]), "given back across the end of its base pages");
        give_span(r);
    }
    let p = span(4 * SUPER, h).expect("a span of the pool zone");
    assert_eq!(base(p.as_ptr() as usize, 4), [true, true, false, false], "a span under pool_lazy_min");
    // SAFETY: ours, given once.
    unsafe { give_span(p) };
}
