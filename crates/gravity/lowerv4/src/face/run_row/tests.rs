use super::*;
use crate::rep::word::order::{fold, int_order, Folded};
use gravity_abi::breaker::KeyKind;
use gravity_decompose::catalog::typefacts::{row_of, KeyColl};
use gravity_decompose::ops::shared::sort::KeyImage;
use gravity_interp::Interp;
use gravity_ir::builder::ProgramBuilder;

fn key(resno: i16, desc: bool, nulls_first: bool) -> SortKey {
    let (kind, image, coll) = (KeyKind::I64, KeyImage::Raw, KeyColl::NONE);
    SortKey {
        resno,
        opno: 0,
        desc,
        nulls_first,
        kind,
        image,
        scale: 0,
        coll,
        own_family: false,
        no_proc: None,
        eq_tie: false,
        hashed: false,
        apart: false,
        per_row: false,
    }
}

fn col(typid: u32) -> Col {
    Col {
        tf: *row_of(typid).expect("type facts"),
        form: Form::Word,
    }
}

/// The datum `v` of type `typid` (NULL when `null`) through its key pair and back.
fn back(typid: u32, v: i64, null: bool, desc: bool, nulls_first: bool) -> (i64, bool) {
    let (cols, sk) = (vec![col(typid)], key(1, desc, nulls_first));
    let (slots, words) = places(&cols, &[sk], None, &[false], &[None]);
    assert_eq!(words, 0, "type {typid} lies in its key");
    let k = crate::rep::keylane::keys(0, &[sk], None, &[None], &|_, _| (0, false, false)).0;
    let s = Shape {
        cols,
        slots,
        words,
        keys: k,
        row_bytes: 16,
        bare: false,
        spec: 0,
        rec_off: 16,
    };
    let tf = s.cols[0].tf;
    let mut pb = ProgramBuilder::new();
    let f = pb.declare_func("back", &[Type::I64, Type::I64], &[Type::I64, Type::I64]);
    let mut b = pb.define(f);
    let (v_in, n_in, zero) = (b.params()[0], b.params()[1], b.iconst(Type::I64, 0));
    let null_in = b.icmp(IntCond::Ne, n_in, zero);
    let w = int_order(
        &mut b,
        v_in,
        tf.typlen,
        tf.image.int_signed().expect("an integer"),
    );
    let Folded::Pair(pair) = fold(&mut b, w, Some(null_in), false, desc, nulls_first) else {
        panic!("a run's key is a pair")
    };
    let slot = b.declare_stack_slot(16, 8);
    let row = b.stack_addr(slot);
    b.store(row, 0, pair[0]);
    b.store(row, 8, pair[1]);
    let (got, n) = s.load(&mut b, row, 0, false);
    let one = b.iconst(Type::I64, 1);
    let n = b.select(n.expect("may be NULL"), one, zero);
    b.ret(&[got, n]);
    let out = Interp::new(&pb.finish())
        .run(f, &[v as u64, null as u64])
        .expect("runs");
    (out[0] as i64, out[1] != 0)
}

#[test]
fn a_key_gives_its_column_back() {
    let (i2, i4) = (i16::MIN as i64, i32::MIN as i64);
    let types: [(u32, &[i64]); 8] = [
        (16, &[0, 1]),
        (21, &[i2, -1, 0, 7, !i2]),
        (23, &[i4, -1, 0, 7, !i4]),
        (1082, &[i4, -3, 9, !i4]),
        (26, &[0, 7, u32::MAX as i64]),
        (20, &[i64::MIN, -1, 0, i64::MAX]),
        (790, &[i64::MIN, 5, i64::MAX]),
        (1184, &[i64::MIN, 5, i64::MAX]),
    ];
    for (typid, vals) in types {
        for (desc, first) in [(false, false), (false, true), (true, false), (true, true)] {
            for &v in vals {
                assert_eq!(
                    back(typid, v, false, desc, first),
                    (v, false),
                    "type {typid} desc {desc} first {first}"
                );
            }
            assert_eq!(
                back(typid, 0, true, desc, first),
                (0, true),
                "a NULL of type {typid}"
            );
        }
    }
}

/// The key words of `rows` sorted by (column, descending) `by`; the columns read back are checked.
fn shared(types: &[u32], by: &[(i16, bool)], rows: &[Vec<i64>]) -> (usize, Vec<Vec<u64>>) {
    let cols: Vec<Col> = types.iter().map(|&t| col(t)).collect();
    let sk: Vec<SortKey> = by.iter().map(|&(c, desc)| key(c, desc, false)).collect();
    let (none, never) = (vec![false; cols.len()], u64::MAX);
    let (heads, parts) = pack(&cols, &sk, None, &none, never);
    let (slots, words) = places(&cols, &heads, None, &none, &parts);
    let no_tails = vec![None; cols.len()];
    let keys = crate::rep::keylane::keys(0, &heads, None, &no_tails, &|_, _| (0, false, false)).0;
    let (n, pairs) = (cols.len(), keys.len());
    let s = Shape {
        cols,
        slots,
        words,
        bare: true,
        keys,
        row_bytes: 0,
        spec: 0,
        rec_off: 0,
    };
    let ty = vec![Type::I64; n];
    let mut pb = ProgramBuilder::new();
    let f = pb.declare_func("shared", &ty, &vec![Type::I64; n + 2 * pairs]);
    let mut b = pb.define(f);
    let no = b.bconst(false);
    let vals: Vec<(Value, Value)> = b.params().to_vec().into_iter().map(|v| (v, no)).collect();
    let mut out: Vec<[Value; 2]> = Vec::new();
    for k in &s.keys {
        let c = k.col as usize;
        let tf = &s.cols[c].tf;
        let w = int_order(
            &mut b,
            vals[c].0,
            tf.typlen,
            tf.image.int_signed().expect("an integer"),
        );
        let Folded::Pair(p) = fold(&mut b, w, Some(no), false, k.desc, false) else {
            panic!("a run's key is a pair")
        };
        out.push(p);
    }
    s.share(&mut b, &vals, &mut out);
    let slot = b.declare_stack_slot(16 * pairs as u32, 8);
    let row = b.stack_addr(slot);
    let mut ret: Vec<Value> = out.into_iter().flatten().collect();
    ret.iter()
        .enumerate()
        .for_each(|(i, &w)| b.store(row, 8 * i as i32, w));
    for (c, val) in vals.iter().enumerate().take(n) {
        let got = match s.word_at(c) {
            Some(_) => val.0,
            None => s.load(&mut b, row, c, true).0,
        };
        ret.push(got);
    }
    b.ret(&ret);
    let p = pb.finish();
    let run = |r: &Vec<i64>| {
        let args: Vec<u64> = r.iter().map(|&v| v as u64).collect();
        let mut out = Interp::new(&p).run(f, &args).expect("runs");
        assert_eq!(out.split_off(2 * pairs), args, "types {types:?} by {by:?}");
        out
    };
    (pairs, rows.iter().map(run).collect())
}

#[test]
fn keys_that_are_never_null_share_a_pair() {
    let (i2, i4, i8) = (i16::MIN as i64, i32::MIN as i64, i64::MIN);
    // int8, int4, int2, bool, oid, date
    let types = [20, 23, 21, 16, 26, 1082];
    let vals: [&[i64]; 6] = [
        &[i8, -1, 0, !i8],
        &[i4, -1, 0, !i4],
        &[i2, -1, 0, !i2],
        &[0, 1],
        &[0, 7, u32::MAX as i64],
        &[i4, -3, 9],
    ];
    let rows: Vec<Vec<i64>> = (0..400usize)
        .map(|i| {
            vals.iter()
                .enumerate()
                .map(|(c, v)| v[((i * 7919) >> c) % v.len()])
                .collect()
        })
        .collect();
    let plans: [(&[i16], usize); 9] = [
        (&[2, 6], 1),
        (&[2, 6, 1], 1),
        (&[1, 2, 6], 1),
        (&[2, 1, 6], 2),
        (&[4, 2, 3, 6, 5], 2),
        (&[3, 3, 2], 3),
        (&[1], 1),
        (&[1, 1], 2),
        (&[5, 4, 3, 2, 1, 6], 2),
    ];
    for (by, pairs) in plans {
        for turn in 0..4 {
            let by: Vec<(i16, bool)> = by
                .iter()
                .enumerate()
                .map(|(i, &c)| (c, (turn >> (i % 2)) & 1 == 1))
                .collect();
            let (n, got) = shared(&types, &by, &rows);
            assert_eq!(n, pairs, "{by:?}");
            let want = |x: &[i64], y: &[i64]| {
                by.iter().fold(core::cmp::Ordering::Equal, |o, &(c, desc)| {
                    let k = x[c as usize - 1].cmp(&y[c as usize - 1]);
                    o.then(if desc { k.reverse() } else { k })
                })
            };
            for (x, gx) in rows.iter().zip(&got) {
                for (y, gy) in rows.iter().zip(&got) {
                    assert_eq!(gx.cmp(gy), want(x, y), "{by:?}: {x:?} {y:?}");
                }
            }
        }
    }
}

/// A float (-0 and 0 are one key), a "char", an unsigned 8-byte word and a column a comparator reads keep a word.
#[test]
fn other_columns_keep_their_word() {
    let cols: Vec<Col> = [701, 23, 18, 5069, 20, 23].map(col).to_vec();
    let keys: Vec<SortKey> = (1..=5).map(|i| key(i, false, false)).collect();
    let (slots, words) = places(
        &cols,
        &keys,
        None,
        &[false, false, false, false, true, false],
        &[None; 6],
    );
    let own: Vec<bool> = slots.iter().map(|s| matches!(s, Slot::Word(_))).collect();
    assert_eq!((own, words), (vec![true, false, true, true, true, true], 5));
}
