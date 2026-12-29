use super::*;

/// An open part of its own at each call, each on an inode of its own (no registry here).
fn a_part(ino: u64) -> Arc<OpenPart> {
    let bytes = crate::tests::ino_reuse::part_bytes(1);
    Arc::new(
        OpenPart::open(
            Box::new(pgrc_read::MemPartIo::new(bytes, 0x4D33_4801_0000_0059, ino)),
            &pgrc_read::PartExpect::none(),
        )
        .expect("open part"),
    )
}

fn cols(tag: u64) -> Vec<ColBuf> {
    let mut c = vec![ColBuf::new(), ColBuf::new()];
    c[0].datums[0] = tag;
    c
}

fn two() -> [ColSchema; 2] {
    [
        crate::tests::ino_reuse::int8_schema(1),
        crate::tests::ino_reuse::int8_schema(2),
    ]
}

#[test]
fn an_unarmed_relation_keeps_its_buffers() {
    disarm_all();
    let mut c = cols(11);
    offer(1, (&a_part(1), 0), (&two(), None), 5, &mut c);
    assert_eq!(c[0].datums[0], 11);
    assert!(held(1).is_empty());
}

#[test]
fn an_armed_relation_swaps_buffers_and_keeps_two_granules() {
    disarm_all();
    arm(2);
    let p = a_part(2);
    let mut c = cols(21);
    offer(2, (&p, 0), (&two(), None), 5, &mut c);
    assert_eq!(c.len(), 2);
    assert_eq!(c[0].datums[0], 0, "a spare set came back");
    c[0].datums[0] = 22;
    offer(2, (&p, 1), (&two(), None), 5, &mut c);
    c[0].datums[0] = 23;
    offer(2, (&p, 2), (&two(), None), 5, &mut c);
    assert_eq!(held(2), vec![1, 2]);
    assert_eq!(
        c[0].datums[0], 21,
        "the evicted granule's buffers are the spare: nothing allocated once warm"
    );
    offer(2, (&p, 2), (&two(), None), 5, &mut c);
    assert_eq!(held(2), vec![1, 2], "a held granule is not offered twice");
    disarm_all();
    assert!(held(2).is_empty());
}

/// A column dropped by a cascade publishes no generation: the granule held from before answers no later reader.
#[test]
fn a_granule_answers_only_for_the_columns_it_was_decoded_for() {
    use crate::tests::ino_reuse::int8_schema;
    disarm_all();
    arm(4);
    let p = a_part(4);
    offer(4, (&p, 0), (&two(), None), 5, &mut cols(41));
    let found = |schemas: &[ColSchema]| {
        CACHE.with(|c| {
            c.borrow()
                .entries
                .iter()
                .any(|e| e.holds(&p, 0, schemas, |_, _| true))
        })
    };
    assert!(found(&two()));
    assert!(!found(&[int8_schema(2)]), "the first column dropped");
    assert!(
        !found(&[int8_schema(1), int8_schema(3)]),
        "another column dropped after a ROLLBACK TO"
    );
    offer(
        4,
        (&p, 0),
        (&[int8_schema(2)], None),
        5,
        &mut vec![ColBuf::new()],
    );
    assert!(found(&[int8_schema(2)]) && found(&two()));
    disarm_all();
}

/// A column added again after a ROLLBACK TO has the number of the one that went: a fill of the old one is none of its own.
#[test]
fn a_granule_answers_only_for_the_fills_it_was_decoded_with() {
    disarm_all();
    arm(6);
    let p = a_part(7);
    let fills = |v| [Fill::Null, Fill::Word(v)];
    let present = [true, false];
    let put = |v| {
        let l = Lacks {
            present: &present,
            fills: &fills(v),
        };
        offer(6, (&p, 0), (&two(), Some(l)), 5, &mut cols(61));
    };
    let found = |v| {
        CACHE.with(|c| {
            let c = c.borrow();
            c.entries
                .iter()
                .any(|e| e.holds(&p, 0, &two(), |c, f| fills(v)[c] == *f))
        })
    };
    put(5);
    assert!(found(5) && !found(7));
    put(7);
    assert!(found(5) && found(7), "another fill is another granule");
    disarm_all();
}

/// A rewrite in one transaction numbers its generation and part as the old file did: the held granule answers no reader of it.
#[test]
fn a_granule_answers_only_for_the_part_it_was_decoded_from() {
    disarm_all();
    arm(5);
    let (old, new) = (a_part(5), a_part(6));
    offer(5, (&old, 0), (&two(), None), 5, &mut cols(51));
    let found = |p: &Arc<OpenPart>| {
        CACHE.with(|c| {
            c.borrow()
                .entries
                .iter()
                .any(|e| e.holds(p, 0, &two(), |_, _| true))
        })
    };
    assert!(found(&old) && !found(&new));
    disarm_all();
}

#[test]
fn a_bulk_scans_relation_refetches_private_until_statement_end() {
    disarm_all();
    note_bulk(3);
    CACHE.with(|c| {
        let c = c.borrow();
        assert_eq!(refetch_residency(&c, 3), Residency::Private);
        assert_eq!(refetch_residency(&c, 4), Residency::Cached);
    });
    disarm_all();
    CACHE.with(|c| assert_eq!(refetch_residency(&c.borrow(), 3), Residency::Cached));
}

fn col_entry(cc: &mut ColCache, granule: u32, bytes: usize, used: u64) {
    let key = ColKey {
        part: [7; 16],
        granule,
        attno: 3,
    };
    cc.entries.push(ColEntry {
        key,
        part: Weak::new(),
        rows: 1,
        buf: ColBuf::unallocated(),
        bytes,
        used,
    });
    cc.bytes += bytes;
    cc.index.insert(key, cc.entries.len() - 1);
}

/// Least recently used goes first, never what the current fetch read, and the index follows the entries moved.
#[test]
fn the_column_cache_evicts_lru_but_never_the_current_fetchs() {
    let mut cc = ColCache {
        tick: 10,
        ..ColCache::default()
    };
    col_entry(&mut cc, 0, 100, 4);
    col_entry(&mut cc, 1, 100, 2);
    col_entry(&mut cc, 2, 100, 10);
    col_entry(&mut cc, 3, 100, 7);
    cc.make_room(150, 400);
    let mut left: Vec<u32> = cc.entries.iter().map(|e| e.key.granule).collect();
    left.sort_unstable();
    assert_eq!(left, vec![2, 3], "granules 1 then 0 (the oldest) went");
    assert_eq!(cc.bytes, 200);
    for (i, e) in cc.entries.iter().enumerate() {
        assert_eq!(cc.index[&e.key], i, "the index follows a swap_remove");
    }
    cc.make_room(1000, 400);
    assert_eq!(
        cc.entries.iter().map(|e| e.key.granule).collect::<Vec<_>>(),
        vec![2],
        "the current fetch's entry stays past the cap"
    );
    assert_eq!(cc.spare.len(), 3);
}

/// The column cache empties at transaction end (`disarm_all`) and keeps its counters.
#[test]
fn the_column_cache_clears_at_disarm_and_keeps_its_counters() {
    COLS.with(|c| {
        let mut cc = c.borrow_mut();
        col_entry(&mut cc, 0, 64, 1);
        cc.stats.decoded += 2;
    });
    let before = col_stats();
    disarm_all();
    COLS.with(|c| {
        assert!(
            c.borrow().entries.is_empty() && c.borrow().index.is_empty() && c.borrow().bytes == 0
        )
    });
    assert_eq!(col_stats(), before);
}

/// A scan's first touch of a column granule slices it, the second decodes it; a new scan slices again.
#[test]
fn a_first_touch_slices_and_a_second_decodes() {
    let k = |granule: u32, attno: u32| ColKey {
        part: [9; 16],
        granule,
        attno,
    };
    let mut t = Touches::new();
    assert!(first_touch(&mut t.seen, k(0, 1)));
    assert!(
        first_touch(&mut t.seen, k(0, 2)),
        "another column of the granule"
    );
    assert!(
        first_touch(&mut t.seen, k(1, 1)),
        "another granule of the column"
    );
    assert!(!first_touch(&mut t.seen, k(0, 1)), "the second touch");
    assert!(
        first_touch(&mut Touches::new().seen, k(0, 1)),
        "a new scan slices again"
    );
    let mut cc = ColCache::default();
    cc.slices.resize_with(2, crate::scan::SliceBuf::new);
    cc.stats.sliced = 3;
    cc.clear();
    assert_eq!(cc.slices.len(), 2, "the slice buffers stay");
    assert_eq!(cc.stats.sliced, 3, "the counters stay");
    let mut seen = std::collections::HashSet::new();
    for g in 0..SEEN_CAP as u32 {
        assert!(first_touch(&mut seen, k(g, 1)));
    }
    assert!(
        !first_touch(&mut seen, k(7, 1)),
        "a held key at the cap is a second touch"
    );
    assert!(
        first_touch(&mut seen, k(SEEN_CAP as u32, 1)),
        "a new key at the cap: the set forgets, then records it"
    );
    assert_eq!(seen.len(), 1);
    assert!(first_touch(&mut seen, k(7, 1)), "forgotten: sliced again");
}

/// A part that opens on a dropped part's inode, of the same length and footer offset, derives the same uuid: the column
/// cache must not answer its fetch with the dropped part's column.
#[test]
fn d4674_an_entry_answers_only_for_the_part_that_decoded_it() {
    use pgrc_format::class::{CollationClass, StorageClass, TypeSemantics};
    use pgrc_read::{MemPartIo, PartExpect};
    // a distinctive device: the uuid is the identity's hash
    const DEV: u64 = 0x4D33_4801_0000_4674;
    const INO: u64 = 4674;
    let open = |v: i64| {
        let bytes = crate::tests::ino_reuse::part_bytes(v);
        Arc::new(
            OpenPart::open(
                Box::new(MemPartIo::new(bytes, DEV, INO)),
                &PartExpect::none(),
            )
            .expect("open part"),
        )
    };
    let schemas = [ColSchema {
        attno: 1,
        class: StorageClass::ByvalWord {
            width: 8,
            signed: true,
        },
        typlen: 8,
        typbyval: true,
        typalign: b'd',
        collation_class: CollationClass::C,
        semantics: TypeSemantics::SignedInt,
    }];
    let mut cc = ColCache::default();
    let a = open(11);
    let key = ColKey {
        part: a.uuid(),
        granule: 0,
        attno: 1,
    };
    let i = cc
        .decode(&a, (schemas.len(), 0, &schemas[0]), 0, 1, key, COL_CAP)
        .expect("decode a");
    assert_eq!(cc.entries[i].buf.datums[0] as i64, 11);
    assert_eq!(
        cc.held(&key, &a),
        Some(i),
        "a hit for the part that decoded it"
    );
    drop(a);
    // the same inode, length and footer: the same uuid, other rows
    let b = open(22);
    assert_eq!(
        b.uuid(),
        key.part,
        "the same device, inode, length and footer derive the same uuid"
    );
    assert_eq!(
        cc.held(&key, &b),
        None,
        "never a hit for another part of the uuid"
    );
    assert!(
        cc.entries.is_empty() && cc.index.is_empty() && cc.bytes == 0,
        "the other part's entry went"
    );
    let j = cc
        .decode(&b, (schemas.len(), 0, &schemas[0]), 0, 1, key, COL_CAP)
        .expect("decode b");
    assert_eq!(cc.entries[j].buf.datums[0] as i64, 22, "b's own column");
    assert_eq!(cc.held(&key, &b), Some(j));
}

/// A column dropped between two reads moves the later ones down a place, while a part's cursors live on: each road
/// reads the column it names.
#[test]
fn cursors_kept_over_a_dropped_column_read_the_column_named() {
    use crate::scan::{decode_one_column, decode_one_row};
    use crate::tests::ino_reuse::{int8_schema, row_part_bytes};
    use pgrc_read::{MemPartIo, PartExpect};
    let part = Arc::new(
        OpenPart::open(
            Box::new(MemPartIo::new(
                row_part_bytes(&[11, 22]),
                0x4D33_4801_0000_0006,
                4347,
            )),
            &PartExpect::none(),
        )
        .expect("open part"),
    );
    let (before, after) = ([int8_schema(1), int8_schema(2)], [int8_schema(2)]);
    let b = codec_binding();
    let mut pc = PartCursors::new(&part, Residency::Cached);
    let mut one = SliceBuf::new();
    assert_eq!(
        decode_one_row(&mut pc, b, 2, 0, &before[0], 0, 0, &mut one).expect("a"),
        Some(11)
    );
    assert_eq!(
        decode_one_row(&mut pc, b, 1, 0, &after[0], 0, 0, &mut one).expect("b"),
        Some(22),
        "one row"
    );
    let mut pc = PartCursors::new(&part, Residency::Cached);
    let mut buf = ColBuf::new();
    decode_one_column(&mut pc, b, 2, 0, &before[0], 0, &mut buf).expect("a");
    decode_one_column(&mut pc, b, 1, 0, &after[0], 0, &mut buf).expect("b");
    assert_eq!(buf.datums[0], 22, "one column");
    let mut pc = PartCursors::new(&part, Residency::Cached);
    let mut cols = [ColBuf::new(), ColBuf::new()];
    decode_granule(&mut pc, b, &before, 0, &mut cols, None).expect("both");
    assert_eq!((cols[0].datums[0], cols[1].datums[0]), (11, 22));
    decode_granule(&mut pc, b, &after, 0, &mut cols[..1], None).expect("b");
    assert_eq!(cols[0].datums[0], 22, "a granule");
}
