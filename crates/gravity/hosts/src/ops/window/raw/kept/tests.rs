use super::super::store_tests::uncharged;
use super::Store;
use mcx::MemoryContext;

fn text(byte: u8, n: usize) -> Vec<u8> {
    let mut v = ((n as u32 + 4) << 2).to_le_bytes().to_vec(); // alloc: Cold
    v.resize(n + 4, byte); // alloc: Cold
    v
}

/// Each partition's rows read back right, a text they repeat stored once a segment.
#[test]
fn repeated_values_are_stored_once() {
    let cols = [
        (8, true),
        (-1, false),
        (-1, false),
        (-1, false),
        (16, false),
    ];
    let copies = MemoryContext::new("t"); // alloc: Cold
    let mut s = Store::new(uncharged(&cols), uncharged(&[false; 5]), copies);
    let (part, mut peak) = (3000u64, 0);
    for n in 0..10 * part {
        let p = n / part;
        if n % part == 0 {
            s.release_before(n);
        }
        // NULL now and then in the third partition, another text in each row of the fourth
        let own = text(n as u8, 1 + n as usize % 40);
        let shared = text((p + (p == 3) as u64 * n) as u8, 300);
        let null = p == 2 && n % 2 == 0;
        // the same in two partitions: its first copy is gone
        let fixed = [p / 2, 7];
        let at = |v: &[u8]| v.as_ptr() as u64;
        let nulls = u64::from_le_bytes([0, null as u8, 0, 0, 0, 0, 0, 0]);
        let fixed_at = fixed.as_ptr() as u64;
        let first = at(if null { &own } else { &shared });
        let rec = [n, first, at(&own), at(&own), fixed_at, nulls];
        // SAFETY: a live record of five cells.
        let kept = unsafe {
            assert_eq!(s.put(rec.as_ptr(), false, false).unwrap(), 0);
            s.at(n).add(2).read()
        };
        assert_ne!(kept, at(&own), "row {n}'s copy");
        peak = peak.max(s.census().0);
        if n % part != part - 1 {
            continue;
        }
        let mut texts = std::collections::HashSet::new(); // alloc: Cold
        for r in n + 1 - part..=n {
            s.held(r).unwrap();
            // SAFETY: row `r` is held.
            unsafe {
                let row = core::slice::from_raw_parts(s.at(r), 6);
                let read = |w: u64, n: usize| core::slice::from_raw_parts(w as *const u8, n);
                let own = text(r as u8, 1 + r as usize % 40);
                assert_eq!((row[0], read(row[2], own.len())), (r, &own[..]), "row {r}");
                assert_eq!(row[2], row[3], "row {r}'s second cell of one value");
                assert_eq!(
                    read(row[4], 8),
                    (p / 2).to_le_bytes(),
                    "row {r}'s fixed value"
                );
                if row[5] >> 8 & 0xff == 0 {
                    let shared = text((p + (p == 3) as u64 * r) as u8, 300);
                    assert_eq!(read(row[1], 304), shared, "row {r}'s repeated text");
                    texts.insert(row[1]); // alloc: Cold
                }
            }
        }
        let segs = s.census().3;
        assert!(
            texts.len() <= segs || p == 3,
            "{} copies in {segs}",
            texts.len()
        );
    }
    assert!(peak < 6 << 20, "{peak} bytes");
}
