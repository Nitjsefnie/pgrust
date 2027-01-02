use tuplesort::SortComparator::{self, Bool, Int16, Int32, SignedI64, Uint32};

use super::{Code, Image, Merge, Words, PIECE};

fn mix(n: u64) -> u64 {
    let n = (n ^ n >> 31).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (n ^ n >> 29).wrapping_mul(0xbf58_476d_1ce4_e5b9)
}

/// A tuple as `index_form_tuple` lays it out; no values: its one key is NULL.
fn tuple(tid: u64, values: &[(u32, i64)]) -> [u8; 16] {
    let mut t = [0u8; 16];
    let info = 16 | if values.is_empty() { 0x8000u16 } else { 0 };
    for (i, half) in [(tid >> 32) as u16, (tid >> 16) as u16, tid as u16, info]
        .iter()
        .enumerate()
    {
        t[i * 2..][..2].copy_from_slice(&half.to_ne_bytes());
    }
    let mut at = 8usize;
    for &(size, v) in values {
        let size = size as usize;
        at = at.next_multiple_of(size);
        t[at..][..size].copy_from_slice(&v.to_ne_bytes()[..size]);
        at += size;
    }
    t
}

fn bytes(image: Image) -> [u8; 16] {
    let mut t = [0; 16];
    t[..8].copy_from_slice(&image[0].to_ne_bytes());
    t[8..].copy_from_slice(&image[1].to_ne_bytes());
    t
}

fn merged(mut words: Words) -> Vec<[u8; 16]> {
    let code = words.code;
    words.sort().unwrap();
    let mut merge = Merge::new(words).unwrap();
    let mut out = Vec::new();
    while let Some(w) = merge.peek() {
        out.push(bytes(code.image(w)));
        merge.pop();
    }
    out
}

/// `n` entries of columns `cols`, every value near an end of its type or near zero, one in `nulls` NULL: what comes out
/// is what went in, in the order of the values themselves.
fn check(cols: &[(SortComparator, bool)], nulls_first: bool, n: u64, nulls: u64) {
    let code = Code::new(cols, nulls_first).expect("integers of eight bytes");
    let mut words = Words::new(code, 1 << 20);
    let mut all = Vec::new();
    for i in 0..n {
        let tid = (mix(i) & 0xffff_ffff) << 16 | (i % 290 + 1);
        let mut values = Vec::new();
        for (c, (cmp, _)) in cols.iter().enumerate() {
            let near = (mix(i * 8 + c as u64) % 7) as i64 - 3;
            let end = mix(i * 8 + c as u64 + 99) % 3;
            let (size, low, high) = match cmp {
                Int16 => (2, i16::MIN as i64, i16::MAX as i64),
                Int32 => (4, i32::MIN as i64, i32::MAX as i64),
                Uint32 => (4, 0, u32::MAX as i64),
                _ => (8, i64::MIN, i64::MAX),
            };
            let v = match end {
                0 => low + near.abs(),
                1 => high - near.abs(),
                _ => near.max(low),
            };
            values.push((size, v));
        }
        if nulls > 0 && i % nulls == 0 {
            values.clear();
        }
        let t = tuple(tid, &values);
        assert!(words.put_image(&t).unwrap());
        let order: Vec<i128> = values
            .iter()
            .zip(cols)
            .map(|(v, c)| if c.1 { -(v.1 as i128) } else { v.1 as i128 })
            .collect();
        all.push((values.is_empty() != nulls_first, order, tid, t));
    }
    all.sort();
    let want: Vec<[u8; 16]> = all.into_iter().map(|e| e.3).collect();
    assert!(
        merged(words) == want,
        "{} columns, nulls first {nulls_first}",
        cols.len()
    );
}

#[test]
fn words_come_out_in_the_order_of_their_values() {
    for desc in [false, true] {
        for cmp in [Int16, Int32, Uint32, SignedI64] {
            for nulls_first in [false, true] {
                check(&[(cmp, desc)], nulls_first, 3000, 5);
            }
        }
        check(&[(Int32, desc), (Int32, !desc)], desc, 3000, 0);
        check(&[(Int16, desc), (Uint32, false)], false, 3000, 0);
        check(
            &[(Int16, desc), (Int16, true), (Int32, false)],
            true,
            3000,
            0,
        );
        check(
            &[(Int16, true), (Int16, desc), (Int16, false), (Int16, !desc)],
            false,
            3000,
            0,
        );
    }
}

#[test]
fn words_of_several_pieces_are_merged() {
    check(&[(Int32, false)], false, PIECE as u64 * 2 + 5, 1000);
}

#[test]
fn what_is_no_word_is_not_taken() {
    assert!(Code::new(&[(Bool, false)], false).is_none());
    assert!(Code::new(&[(Int32, false), (SignedI64, false)], false).is_none());
    assert!(Code::new(&[(Int16, false); 5], false).is_none());
    let two = Code::new(&[(Int32, false), (Int32, false)], false).unwrap();
    let mut words = Words::new(two, 1);
    assert!(!words.put(1, None).unwrap(), "a NULL among several columns");
    assert!(!words.put_image(&[0; 24]).unwrap(), "a longer tuple");
    let taken = (1..100)
        .take_while(|&i| words.put(i, Some(i)).unwrap())
        .count();
    assert_eq!(taken, 1024 / 40, "what the sort would hold in a KiB");
}

#[test]
fn a_hand_over_brings_back_what_was_put() {
    let code = Code::new(&[(Int32, true)], true).unwrap();
    let mut words = Words::new(code, 1 << 20);
    let value = |i: u64| [(4, 77 - i as i64)];
    let all: Vec<_> = (0..1000)
        .map(|i| tuple(i + 1, &value(i)[usize::from(i % 9 == 0)..]))
        .collect();
    for t in &all {
        assert!(words.put_image(t).unwrap());
    }
    words.sort().unwrap();
    let mut back = Vec::new();
    let put = &mut |t: &Image| {
        back.push(bytes(*t));
        Ok(())
    };
    words.hand_over(put).unwrap();
    assert!(back == all);
}

#[test]
fn nulls_are_no_duplicates() {
    for nulls_first in [false, true] {
        let code = Code::new(&[(SignedI64, false)], nulls_first).unwrap();
        let mut words = Words::new(code, 1 << 10);
        for (tid, data) in [
            (1, Some(0)),
            (2, Some(0)),
            (3, Some(1)),
            (4, None),
            (5, None),
        ] {
            assert!(words.put(tid, data).unwrap());
        }
        let w = &words.pieces[0];
        assert!(code.same_key(w[0], w[1]));
        assert!(!code.same_key(w[1], w[2]));
        assert!(!code.same_key(w[3], w[4]));
        assert!(!code.same_key(w[0], w[3]) && !code.same_key(w[3], w[0]));
    }
}
