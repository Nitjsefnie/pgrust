use crate::t_table_owner_dense::{own_flagged, Flagged, Group};
use gravity_abi::breaker::{KeyKind, RecordLayout, SlotKind};
use gravity_abi::hash::KeyHash;
use gravity_exec::table::owner::bind;
use gravity_kernels::table::names::{group_number, names_stride, names_words};
use gravity_program::{GroupNames, OwnerDesc, ACC_SLOT_BASE};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicU64;

#[test]
fn numbered_pairs_answer_their_groups_words() {
    let names = GroupNames {
        word: 1,
        stride: names_stride(3) as u16,
        first: ACC_SLOT_BASE + 1,
    };
    let table: Vec<AtomicU64> = (0..names_words(names.stride as usize))
        .map(|_| Default::default())
        .collect();
    let pair = RecordLayout::new_nn(&[KeyKind::I64], &[SlotKind::Count]);
    let acc = RecordLayout::new(
        &[KeyKind::I64; 2],
        &[
            SlotKind::Count,
            SlotKind::Count,
            SlotKind::Count,
            SlotKind::MinCode,
            SlotKind::Count,
        ],
    );
    let (mut pairs, mut want, mut seen) = (Vec::new(), BTreeMap::new(), BTreeSet::new());
    for i in 0..30_000u64 {
        let (k, tag, null, x) = (i % 700, i % 2, i % 10 == 0, i * 13 % 90);
        let words = [k, k % 5];
        let entry = [
            KeyHash::of(&words).to_abi() | 1,
            words[0],
            words[1],
            9 << 32 | (k + 1),
        ];
        let n = unsafe {
            group_number(
                core::ptr::null_mut(),
                table.as_ptr() as u64,
                entry.as_ptr(),
                2,
                names.stride as u64,
            )
        };
        let word = (n as u64) << GroupNames::NUMBER_SHIFT
            | tag << 32
            | if null { 1 << GroupNames::NULL_BIT } else { x };
        pairs.push(Flagged {
            keys: vec![word],
            rows: 1,
        });
        let e: &mut [i64; 3] = want.entry(k).or_default();
        e[1] += (tag == 0) as i64;
        if !null && seen.insert((k, tag, x)) {
            e[if tag == 0 { 0 } else { 2 }] += 1;
        }
    }
    let d = OwnerDesc::numbered(pair, acc, 700, names).tagged(ACC_SLOT_BASE + 2, 32);
    let fns = bind(&d, &mut [0, table.as_ptr() as u64], 3, None);
    let all: Vec<Group> = want
        .iter()
        .map(|(&k, e)| {
            (
                k as i64,
                e[0],
                vec![e[1] as i128, (9i128 << 32) | (k as i128 + 1), e[2] as i128],
            )
        })
        .collect();
    for w in [1usize, 3] {
        let mut got: Vec<Group> = own_flagged(&d, &fns, &pairs, 4, w, 8 << 20)
            .into_iter()
            .flatten()
            .collect();
        got.sort();
        assert_eq!(got, all, "width {w}");
    }
}
