//! Its own binary: the page pool it starts is process-wide.
#![cfg(target_os = "linux")]
use gravity_driver::mem::spill_host::v4::give_inside;

unsafe extern "C" {
    fn mincore(at: *mut u8, len: usize, v: *mut u8) -> i32;
}

const LEN: usize = 6 << 20;
const PAGE: usize = 4096;

#[test]
fn a_region_keeps_its_first_page_when_the_rest_is_given_back() {
    assert!(pagepool::init(&pagepool::Config::from_policy()));
    let hint = pagepool::Hint::new(pagepool::Class::Task, pagepool::Tag::REGION);
    let s = pagepool::span(LEN, hint).expect("the pool's");
    let p = s.as_ptr();
    // SAFETY: the test's own span, `LEN` bytes or more, given once.
    unsafe {
        p.write_bytes(7, LEN);
        let resident = || {
            let mut v = vec![0u8; LEN / PAGE];
            assert_eq!(mincore(p, LEN, v.as_mut_ptr()), 0);
            v.iter().filter(|x| **x & 1 == 1).count()
        };
        assert_eq!(resident(), LEN / PAGE);
        give_inside(p, 200..LEN);
        assert_eq!((resident(), *p, *p.add(PAGE - 1)), (1, 7, 7));
        pagepool::give_span(s);
    }
}
