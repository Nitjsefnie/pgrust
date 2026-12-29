//! `StreamCursor::decode_rows` against `decode_sel`, over every encoding whose extents it cuts and some it leaves whole.
use std::collections::BTreeSet;

use pgrc_format::abi::{ByteArena, DecodeOut, Selection};
use pgrc_format::class::{ColSchema, StorageClass, TypeSemantics};
use pgrc_format::dirlayout::part_file_name;
use pgrc_format::enc::EncodingId;
use pgrc_qa::adapters::Probe;
use pgrc_qa::corpus::{
    append_rows_with_sources, finish_with_sources, open_part_bytes, open_writer, Fixture, OracleVal,
};
use pgrc_qa::{bool_col, f64_col, fixed16_col, int8_col, text_col, XorShift};
use pgrc_read::{StreamCursor, WholeExtent};
use pgrc_write::elect::{CandidateSource, CodecCandidates, ColumnPosture, ReferenceCandidates};
use pgrc_write::publish::{effective_manifest, TxnVerdict};
use pgrc_write::writer::PartCutPolicy;
use pgrc_write::wvfs::WriteVfs;

const ROWS: u64 = 8192 * 18 + 100;

/// The payload of numeric `whole.hundredths`, `whole` in 1..10000.
fn numeric(whole: u64, hundredths: u64) -> Vec<u8> {
    let digits: &[u64] = if hundredths == 0 {
        &[whole]
    } else {
        &[whole, hundredths * 100]
    };
    let mut v = (0x8000u16 | 2 << 7).to_le_bytes().to_vec();
    digits
        .iter()
        .for_each(|d| v.extend_from_slice(&(*d as i16).to_le_bytes()));
    v
}

/// The part's image and its columns' classes.
fn part() -> (Vec<u8>, Vec<StorageClass>) {
    let rnd = |salt: u64, i: u64| XorShift::new(salt << 40 ^ i).next();
    let word = |v: u64| Some(OracleVal::Word(v));
    let bytes = |v: Vec<u8>| Some(OracleVal::Bytes(v));
    let packed = ColSchema {
        semantics: TypeSemantics::PackedNumeric {
            scale: 2,
            precision: 6,
        },
        ..text_col(9)
    };
    type Cell<'a> = &'a dyn Fn(u64) -> Option<OracleVal>;
    let cols: [(ColSchema, Cell<'_>); 9] = [
        (int8_col(1), &|i| word(1000 + rnd(1, i) % 20)),
        (int8_col(2), &|i| {
            if i % 11 == 0 {
                None
            } else {
                word(70_000 * (i / 8192) + rnd(2, i) % 40_000)
            }
        }),
        (int8_col(3), &|i| word((1 << 40) + i * 4 + rnd(3, i) % 4)),
        (int8_col(4), &|i| word(rnd(4, i))),
        (f64_col(5), &|i| word(f64::to_bits(rnd(5, i) as f64 / 7.0))),
        (fixed16_col(6), &|i| {
            bytes([rnd(6, i).to_le_bytes(), rnd(7, i).to_le_bytes()].concat())
        }),
        (text_col(7), &|i| {
            if i % 13 == 5 {
                None
            } else {
                bytes(
                    format!(
                        "{:x} text {}",
                        rnd(8, i),
                        "ab".repeat((rnd(9, i) % 30) as usize)
                    )
                    .into_bytes(),
                )
            }
        }),
        (bool_col(8), &|i| word(rnd(10, i) & 1)),
        (packed, &|i| {
            bytes(numeric(1 + rnd(11, i) % 9999, rnd(12, i) % 100))
        }),
    ];
    let classes = cols.iter().map(|c| c.0.class).collect();
    let fx = Fixture {
        name: "gravity_fetch_rows",
        dir: "/qa/t7390".to_string(),
        spc: 1663,
        db: 5,
        relfilenumber: 7390,
        schema: cols.iter().map(|c| c.0).collect(),
        oracle: cols.iter().map(|c| (0..ROWS).map(c.1).collect()).collect(),
        plans: vec![],
        policy: PartCutPolicy::default(),
    };
    let (fused, cold, packed) = (
        ColumnPosture {
            fused: true,
            ..Default::default()
        },
        ColumnPosture {
            cold: true,
            ..Default::default()
        },
        ColumnPosture {
            numeric: true,
            ..Default::default()
        },
    );
    let cands = CodecCandidates::new(ColumnPosture::default())
        .with_column(1, 0, fused)
        .with_column(3, 0, cold)
        .with_column(9, 0, packed);
    let sources: [&dyn CandidateSource; 2] = [&cands, &ReferenceCandidates];
    let mut vfs = pgrc_qa::simvfs::SimVfs::new();
    vfs.mkdir_path(&fx.dir).expect("mkdir");
    let mut probe = Probe::new(TxnVerdict::Aborted);
    probe.mark(8290, TxnVerdict::InProgress);
    let mut w = open_writer(&fx, 8290).expect("writer");
    append_rows_with_sources(&mut vfs, &mut w, &fx, 0, ROWS, &sources).expect("append");
    finish_with_sources(&mut vfs, &mut w, &sources).expect("finish");
    w.publish(&mut vfs, &probe).expect("publish");
    probe.mark(8290, TxnVerdict::Committed);
    let manifest = effective_manifest(&mut vfs, &fx.dir, &probe, None)
        .expect("effective")
        .expect("committed generation");
    assert_eq!(manifest.parts.len(), 1);
    (
        vfs.snapshot_dir(&fx.dir)
            .remove(&part_file_name(manifest.parts[0].part_no))
            .expect("part file"),
        classes,
    )
}

/// What a decode of `rows` of granule `g` gives: a by-value word, or the image a datum points to.
fn values(
    class: StorageClass,
    rows: &[u16],
    decode: &mut dyn FnMut(&Selection<'_>, &mut DecodeOut<'_>) -> u32,
) -> Vec<Vec<u8>> {
    let (mut datums, mut arena) = (vec![0u64; rows.len()], vec![0u64; 1 << 13]);
    // SAFETY: the arena's own words, as bytes
    let bytes = unsafe { core::slice::from_raw_parts_mut(arena.as_mut_ptr() as *mut u8, 8 << 13) };
    assert_eq!(
        decode(
            &Selection { rows },
            &mut DecodeOut {
                datums: &mut datums,
                arena: ByteArena::new(bytes)
            }
        ) as usize,
        rows.len()
    );
    let mut scratch = [0u8; 8];
    // SAFETY: a pointer datum names an image in the arena, alive here
    datums
        .iter()
        .map(|&d| {
            unsafe { pgrc_format::abi::datum_canonical_bytes(class, d, &mut scratch) }
                .expect("bytes")
                .to_vec()
        })
        .collect()
}

#[test]
fn rows_of_a_granule_read_as_from_the_whole_extent_and_keep_only_the_granule() {
    let (image, cols) = part();
    let binding = pgrc_am::scan::codec_binding();
    let mut cut = BTreeSet::new();
    for (attno, class) in (1u32..).zip(cols) {
        let open = |ino| {
            StreamCursor::open(
                open_part_bytes(&image, ino).expect("part"),
                binding,
                attno,
                0,
            )
            .expect("cursor")
        };
        let (mut whole, mut few) = (open(100 + attno as u64), open(200 + attno as u64));
        let entry = *whole.entry();
        let mut last: Option<WholeExtent> = None;
        for g in (0..few.granule_count()).rev().chain(0..few.granule_count()) {
            let n = few.rows_in_granule(g) as u16;
            let mut nulls = vec![u64::MAX; 128];
            let _ = whole.validity(g, &mut nulls).expect("validity");
            let all = !whole.has_validity_stream();
            let rows: Vec<u16> = [0, 1, 1023, 1024, 4097, 8000, n - 1]
                .into_iter()
                .filter(|&r| r < n && (all || nulls[r as usize / 64] >> (r % 64) & 1 == 1))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let want = values(class, &rows, &mut |s, o| {
                whole.decode_sel(g, s, o).expect("decode_sel")
            });
            let got = values(class, &rows, &mut |s, o| {
                few.decode_rows(g, s, o, &mut last).expect("decode_rows")
            });
            assert_eq!(
                got, want,
                "column {attno}, granule {g}, encoding {}",
                entry.encoding
            );
        }
        // one granule read on a fresh part: the cache holds it alone, and serves it again without the extent
        let part = open_part_bytes(&image, 300 + attno as u64).expect("part");
        let mut one = StreamCursor::open(part.clone(), binding, attno, 0).expect("cursor");
        let idle = part.resident();
        let (mut last, mut again) = (None, None);
        let first = values(class, &[7, 8], &mut |s, o| {
            one.decode_rows(9, s, o, &mut last).expect("decode_rows")
        });
        assert_eq!(
            first,
            values(class, &[7, 8], &mut |s, o| one
                .decode_rows(9, s, o, &mut again)
                .expect("decode_rows"))
        );
        assert!(
            again.is_none(),
            "column {attno}: the second read went to the extent"
        );
        if last.is_some() {
            cut.insert(entry.encoding);
            let kept = part.resident() - idle;
            let _ = values(class, &[7, 8], &mut |s, o| {
                whole.decode_sel(9, s, o).expect("decode_sel")
            });
            let other = open_part_bytes(&image, 400 + attno as u64).expect("part");
            let mut c = StreamCursor::open(other.clone(), binding, attno, 0).expect("cursor");
            let base = other.resident();
            let _ = values(class, &[7, 8], &mut |s, o| {
                c.decode_sel(9, s, o).expect("decode_sel")
            });
            assert!(
                kept * 3 < other.resident() - base,
                "column {attno}: {kept} bytes kept of {}",
                other.resident() - base
            );
        }
    }
    let want = [
        EncodingId::Verbatim,
        EncodingId::ByteFor,
        EncodingId::FforInterleave,
        EncodingId::DeltaFor,
        EncodingId::PackedNumeric,
    ]
    .map(|e| e as u16);
    assert_eq!(
        cut.into_iter().collect::<Vec<_>>(),
        want,
        "the encodings whose extents were cut"
    );
}
