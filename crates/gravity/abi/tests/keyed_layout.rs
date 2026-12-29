use gravity_abi::breaker::{HashAgg, KeyKind, RecordLayout, SlotKind, T1};
use gravity_abi::hash::KeyHash;

const LIVE: u64 = 1 << 62;

#[test]
fn a_table_of_slotless_records_grows_and_keeps_each() {
    let l = RecordLayout::keyed(&[KeyKind::I64; 2], 1);
    let counted = RecordLayout::new_nn(&[KeyKind::I64; 2], &[SlotKind::Count]);
    assert_eq!((l.size(), l.nslots(), counted.size()), (16, 0, 24));
    let limit = HashAgg::bytes(&l, 4096);
    let mut buf = vec![0u64; limit.div_ceil(8) as usize];
    // SAFETY: `buf` holds `limit` bytes and outlives the table.
    let t = unsafe { HashAgg::at(buf.as_mut_ptr() as *mut u8, &l, 8, limit) };
    let key = |i: u64| [i % 7, LIVE | (i % 2) << 32 | i];
    for i in 0..1000 {
        t.find_or_insert(&key(i))
            .expect("the limit holds every key");
    }
    assert!(t.cap >= 1024, "grown from 8 slots: {}", t.cap);
    assert!((0..1000).all(|i| t.find(&key(i)).is_some_and(|r| r.keys() == key(i))));
    assert!(t.find(&key(1000)).is_none());
    assert_eq!(t.len, 1000);
}

/// Its live words are no counts: their sum would overflow.
#[test]
fn a_first_table_of_slotless_records_does_not_fold() {
    let l = RecordLayout::keyed(&[KeyKind::I64; 2], 1);
    let mut buf = vec![0u64; (4 << 20) / 8];
    // SAFETY: `buf` outlives the table, zeroed.
    let t = unsafe { T1::at(buf.as_mut_ptr() as *mut u8, &l, 4, 16 << 10, 4 << 20) } as *mut T1;
    for i in 0..64 {
        let key = [i, LIVE | i];
        // SAFETY: the table is live.
        unsafe { T1::probe(t, &key, KeyHash::of(&key)) };
    }
    // SAFETY: as above.
    let (len, folds) = unsafe { ((*t).len, (*t).folds()) };
    assert!(len > 8 && !folds, "{len} records");
}
