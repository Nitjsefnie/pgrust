use super::*;

#[test]
fn the_pair_orders_flags_then_the_unsigned_word() {
    let mut reg = [0u64; 64];
    let t = unsafe { TopK::at_cap(reg.as_mut_ptr().cast(), 3, 3, 3, TOPK_PAIRS) };
    let ins = |t: &mut TopK, f: u64, w: u64, tag: u64| t.insert(&[f, w, tag], &[0, 0, 0]);
    assert!(ins(t, 2, 0, 1), "a NULL last");
    assert!(ins(t, 1, u64::MAX, 2), "the largest value, before the NULL");
    assert!(ins(t, 1, 7, 3));
    assert_eq!(t.bound(), Some(2), "the first word of row n − 1");
    assert!(!ins(t, 2, 0, 4), "at the bound: does not enter");
    assert!(
        ins(t, 1, 1 << 63, 5),
        "below the largest value: the NULL leaves"
    );
    assert!(
        !ins(t, 1, u64::MAX, 6),
        "equal to row n − 1: does not enter"
    );
    assert!(ins(t, 0, 0, 7), "a NULL first");
    let tags: [u64; 3] = core::array::from_fn(|i| t.row(i).0[2]);
    assert_eq!(tags, [7, 3, 5]);
}

#[test]
fn the_second_key_as_a_pair_and_the_ties_on_the_pair() {
    let mut reg = [0u64; 64];
    let t = unsafe {
        TopK::at_cap(
            reg.as_mut_ptr().cast(),
            2,
            2,
            5,
            TOPK_SECOND | TOPK_PAIRS | TOPK_SECOND_PAIR,
        )
    };
    assert!(t.insert(&[1, 5, 1, 9, 1], &[0; 5]));
    assert!(
        t.insert(&[1, 5, 1, 3, 2], &[0; 5]),
        "the same key, a smaller second: placed before"
    );
    assert!(
        t.insert(&[1, 5, 0, 0, 3], &[0; 5]),
        "a NULL-first second: enters first, the last leaves"
    );
    let tags: [u64; 2] = core::array::from_fn(|i| t.row(i).0[4]);
    assert_eq!(tags, [3, 2]);
    assert!(
        !t.insert(&[1, 5, 1, 3, 4], &[0; 5]),
        "equal to row n − 1 on both pairs"
    );
    let mut reg2 = [0u64; 64];
    let tt = unsafe { TopK::at_cap(reg2.as_mut_ptr().cast(), 2, 6, 3, TOPK_TIES | TOPK_PAIRS) };
    assert_eq!(tt.insert_ties(&[1, 4, 1], &[0; 3]), Some(true));
    assert_eq!(tt.insert_ties(&[2, 0, 2], &[0; 3]), Some(true));
    assert_eq!(
        tt.insert_ties(&[2, 0, 3], &[0; 3]),
        Some(true),
        "a tie on the pair (a NULL equals a NULL) stays"
    );
    assert_eq!(
        tt.insert_ties(&[1, 5, 4], &[0; 3]),
        Some(true),
        "below the bound: the NULLs move past n"
    );
    assert_eq!(
        tt.insert_ties(&[2, 0, 5], &[0; 3]),
        Some(false),
        "past the bound (1, 5): does not enter"
    );
    assert_eq!(tt.len, 4);
    let tags: [u64; 4] = core::array::from_fn(|i| tt.row(i).0[2]);
    assert_eq!(tags, [1, 4, 2, 3]);
}
