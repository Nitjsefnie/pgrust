//! join.dense's packed form, `DRANK`: unique keys over a range they fill thinly. A slot for every key of the range
//! (`DENSE`) takes range x record bytes (16 for a word: 96 MiB for 1.5 million orders whose keys are every fourth
//! number); here the directory holds two words for each 64 keys, which of them are there and how many lie before them,
//! and the slots of the keys that are there follow one another in key order. A partitioned merge puts each worker's
//! records straight into their slots, so the leader never holds them a second time.
use gravity_ir::builder::FunctionBuilder;
use gravity_ir::{IntBinOp, IntCond, IntUnOp, Type, Value};

use crate::frame::env::Env;
use crate::ops::hashjoin::build::DENSE;
use crate::ops::hashjoin::probe::Hv;

mod raw;
pub(crate) use raw::{lay, prepare, put, put_copied};

/// The form's number: `DENSE` with its slots packed; `!4` off the form reads both.
pub(crate) const DRANK: u8 = DENSE | 4;

/// `DENSE` slots up to these bytes stay in reach of the second-level cache, where a probe saves the count.
const SMALL: usize = 1 << 20;

/// Whether `n` unique keys over `span` pack: a slot for each key of the range would take more than `SMALL`, over a fourth
/// of them for keys that are not there.
pub(crate) fn pays(n: usize, span: usize, srec: usize) -> bool {
    span.saturating_mul(srec) > SMALL && span > n + n / 4
}

/// The directory's bytes over `span` keys (the slots follow, a cache line up).
pub(crate) fn words(span: usize) -> usize {
    (span.div_ceil(64) * 16).next_multiple_of(64)
}

/// The form's bytes for `n` records: one slot more, which a probe of an absent key past the last one reads.
pub(crate) fn need(n: usize, span: usize, srec: usize) -> usize {
    words(span) + (n + 1) * srec
}

/// The occupancy word of the key at `o` of the range (its bit: `o & 63`) and its slot's number, under `DENSE` or `DRANK`.
pub(super) fn slot(b: &mut FunctionBuilder<'_>, env: &Env, hv: &Hv, o: Value) -> (Value, Value) {
    let (l_d, l_r, l_o) = (
        b.create_block(&[]),
        b.create_block(&[]),
        b.create_block(&[Type::I64, Type::I64]),
    );
    let (six, form) = (b.iconst(Type::I64, 6), b.iconst(Type::I64, DRANK as i64));
    let wi = b.int_bin(IntBinOp::Ushr, o, six);
    let ranked = b.icmp(IntCond::Eq, hv.form, form);
    b.cond_br(ranked, (l_r, &[]), (l_d, &[]));
    b.switch_to(l_d);
    let wp = b.ptr_add(hv.dir, wi, 8, 0);
    let w = b.load(Type::I64, wp, 0);
    b.br(l_o, &[w, o]);
    b.switch_to(l_r);
    let wp = b.ptr_add(hv.dir, wi, 16, 0);
    let (w, before) = (b.load(Type::I64, wp, 0), b.load(Type::I64, wp, 8));
    let sixty3 = b.iconst(Type::I64, 63);
    let at = b.int_bin(IntBinOp::And, o, sixty3);
    let bit = b.int_bin(IntBinOp::Shl, env.one, at);
    let below = b.int_bin(IntBinOp::Sub, bit, env.one);
    let below = b.int_bin(IntBinOp::And, w, below);
    let below = b.int_un(IntUnOp::Popcnt, below);
    let i = b.int_bin(IntBinOp::Add, before, below);
    b.br(l_o, &[w, i]);
    b.switch_to(l_o);
    let p = b.block_params(l_o);
    (p[0], p[1])
}

#[cfg(test)]
#[allow(unsafe_code)]
pub(crate) mod tests {
    use gravity_driver::{
        BorrowedBatch, Flow, Merge, Partial, PartitionPlan, Region, Sink, SinkRef, State,
    };

    use super::DRANK;
    use crate::ops::hashjoin::build::{
        ALLOW, A_DENSE, DIR, D_VARLENA, END, FLAGS, FORM, F_RANGE, HASH, HDR, HI, LO, LOW, N,
        PHASE, REC, SLOTS, TOP, WORDS,
    };
    use crate::ops::hashjoin::layout::{desc_at, set_pay};
    use crate::ops::hashjoin::rt::{rd, wr, Rt, BUILD_MERGE};

    struct NoRows;
    impl Sink for NoRows {
        fn push(&mut self, _: BorrowedBatch<'_>) -> gravity_driver::Result<Flow> {
            unreachable!("a build's merge pushes no rows")
        }
    }

    const LEN: usize = 2 << 20;

    /// A worker's region of `keys`: 32 B records of the key, the link, a word (3 x key, NULL where 5 divides the key) and
    /// an 8 B varlena holding the key.
    fn worker(keys: &[i64]) -> Vec<u64> {
        let mut buf = vec![0u64; LEN / 8];
        let d = buf.as_mut_ptr() as *mut u8;
        // SAFETY: `buf` is the region; records and images meet nowhere (40 B a key).
        unsafe {
            wr::<u8>(d, PHASE, 1);
            wr::<u8>(d, WORDS, 1);
            wr::<u32>(d, REC, 32);
            set_pay(d, 2);
            wr::<u16>(d, desc_at(1), D_VARLENA);
            wr::<u8>(d, ALLOW, A_DENSE);
            wr::<u8>(d, FLAGS, F_RANGE);
            wr::<u64>(d, N, keys.len() as u64);
            wr::<u64>(d, TOP, (LEN - 8 * keys.len()) as u64);
            wr::<u64>(d, END, LEN as u64);
            wr::<i64>(d, LO, *keys.iter().min().unwrap());
            wr::<i64>(d, HI, *keys.iter().max().unwrap());
            for (i, &k) in keys.iter().enumerate() {
                let (r, back) = (d.add(HDR + 32 * i), 8 * (i + 1));
                wr::<i64>(r, 0, k);
                wr::<u64>(r, 8, ((k % 5 == 0) as u64) << 32 | 7); // a chain of the worker's own
                wr::<i64>(r, 16, 3 * k);
                wr::<u64>(r, 24, back as u64);
                wr::<u64>(d, LEN - back, (k as u64) << 8 | 8 << 1 | 1);
            }
        }
        buf
    }

    /// Both workers' records merged, by partitions or serially, and finished: the leader's region.
    pub(crate) fn merged(a: &[i64], b: &[i64], parts: bool) -> Vec<u64> {
        let (mut wa, mut wb, mut lead) = (worker(a), worker(b), vec![0u64; 1 << 20]);
        let len = 8 * lead.len();
        // SAFETY: the workers' and the leader's buffers outlive every view; the leader (8 MiB) needs no grow.
        unsafe {
            let bytes =
                |w: &mut Vec<u64>| core::slice::from_raw_parts(w.as_mut_ptr() as *const u8, LEN);
            let partials = [
                Partial {
                    ordinal: 0,
                    bytes: bytes(&mut wa),
                    rows_processed: 0,
                },
                Partial {
                    ordinal: 1,
                    bytes: bytes(&mut wb),
                    rows_processed: 0,
                },
            ];
            let (d, sink) = (lead.as_mut_ptr() as *mut u8, &mut NoRows);
            let mut st = State::new(core::slice::from_raw_parts_mut(d, len), SinkRef::of(sink));
            if parts {
                let plan = PartitionPlan {
                    pbits: 3,
                    groups: (a.len() + b.len()) as u64,
                    record: 32,
                };
                BUILD_MERGE
                    .prepare_partitions_in(&mut st, plan, &partials)
                    .unwrap();
                (0..8).for_each(|p| {
                    BUILD_MERGE
                        .merge_partition(Region { ptr: d, len }, p, plan, &partials)
                        .unwrap()
                });
            } else {
                partials
                    .iter()
                    .for_each(|&p| BUILD_MERGE.merge_into(&mut st, p).unwrap());
            }
            BUILD_MERGE.finish(&mut st).unwrap();
        }
        lead
    }

    #[test]
    fn thinly_spread_unique_keys_pack_their_slots() {
        let (a, b): (Vec<i64>, Vec<i64>) = (
            (-900..200_000).rev().filter(|k| k % 8 == 0).collect(),
            (-900..200_000).filter(|k| k % 8 == 5).collect(),
        );
        for parts in [true, false] {
            let mut lead = merged(&a, &b, parts);
            let d = lead.as_mut_ptr() as *mut u8;
            // SAFETY: the finished region of `merged`.
            unsafe {
                assert_eq!(
                    (
                        rd::<u8>(d, FORM),
                        rd::<u8>(d, PHASE),
                        rd::<u64>(d, N) as usize
                    ),
                    (DRANK, 2, a.len() + b.len()),
                    "parts {parts}"
                );
                let (t, lo) = (Rt::of(d, 8 * lead.len()), rd::<i64>(d, LO));
                let end = rd::<u64>(d, SLOTS) as usize + (t.n + 1) * 24;
                assert!(
                    end <= rd::<u64>(d, TOP) as usize
                        && end - (rd::<u64>(d, DIR) as usize) < super::need(t.n, 200_900, 24) + 64
                );
                let first = rd::<u64>(d, rd::<u64>(d, DIR) as usize + 8);
                assert_eq!(
                    first, 0,
                    "parts {parts}: no slot lies before the first key's"
                );
                for k in lo..=rd::<i64>(d, HI) {
                    let o = (k - lo) as usize;
                    let set = rd::<u64>(d, rd::<u64>(d, DIR) as usize + 16 * (o >> 6)) >> (o & 63)
                        & 1
                        != 0;
                    assert_eq!(
                        set,
                        matches!(k.rem_euclid(8), 0) || k % 8 == 5,
                        "parts {parts}, key {k}"
                    );
                    if set {
                        let s = super::raw::place(&t, k);
                        let (link, image) =
                            (rd::<u64>(s, 0), rd::<u64>(d, rd::<u64>(s, 16) as usize));
                        assert_eq!(
                            (link & LOW, link >> 32, rd::<i64>(s, 8)),
                            (0, (k % 5 == 0) as u64, 3 * k),
                            "parts {parts}, key {k}"
                        );
                        assert_eq!(image, (k as u64) << 8 | 17, "parts {parts}, key {k}");
                    }
                }
            }
        }
    }

    /// A build that counts or drops a key's copies keeps a slot for every key, and a region of just the bytes `dir_need`
    /// names holds whichever form is laid.
    #[test]
    fn a_region_of_the_bytes_named_lays_each_build() {
        use crate::ops::hashjoin::build::{A_MULT, DENSE, F_DEDUP};
        use crate::ops::hashjoin::rt::{dir_need, lay_out};
        let mut keys: Vec<i64> = (0..60_000).map(|i| 4 * i).collect();
        for (allow, flags, twice, want) in [
            (0, 0, false, DRANK),
            (A_MULT, 0, true, DENSE),
            (0, F_DEDUP, true, DENSE),
        ] {
            keys[9] = if twice { 0 } else { 36 };
            let mut buf = vec![0u64; 2 * LEN / 8];
            let d = buf.as_mut_ptr() as *mut u8;
            // SAFETY: `buf` is the region: 16 B records (the key, the link) and the bytes named past them.
            unsafe {
                wr::<u8>(d, PHASE, 1);
                wr::<u8>(d, WORDS, 1);
                wr::<u32>(d, REC, 16);
                wr::<u8>(d, ALLOW, A_DENSE | allow);
                wr::<u8>(d, FLAGS, F_RANGE | flags);
                wr::<u64>(d, N, keys.len() as u64);
                wr::<i64>(d, LO, 0);
                wr::<i64>(d, HI, 4 * 59_999);
                for (i, &k) in keys.iter().enumerate() {
                    wr::<i64>(d.add(HDR + 16 * i), 0, k);
                }
                let t = Rt::of(d, 2 * LEN);
                let need = t.dir() + dir_need(&t);
                assert!(need <= 2 * LEN);
                wr::<u64>(d, TOP, need as u64);
                wr::<u64>(d, END, need as u64);
                lay_out(d, need).expect("a region of the bytes named lays out");
                assert_eq!(rd::<u8>(d, FORM), want, "allow {allow}, flags {flags}");
            }
        }
    }

    #[test]
    fn a_key_that_comes_twice_lays_a_chained_form() {
        use crate::ops::hashjoin::build::DCHAIN;
        let (a, mut b): (Vec<i64>, Vec<i64>) = (
            (0..200_000).filter(|k| k % 8 == 0).collect(),
            (0..200_000).filter(|k| k % 8 == 5).collect(),
        );
        b[77] = a[5];
        for (parts, want) in [(true, HASH), (false, DCHAIN)] {
            let lead = merged(&a, &b, parts);
            // SAFETY: the finished region of `merged`.
            assert_eq!(
                unsafe { rd::<u8>(lead.as_ptr() as *const u8, FORM) },
                want,
                "parts {parts}"
            );
        }
    }
}
