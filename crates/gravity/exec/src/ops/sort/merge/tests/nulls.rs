use super::*;

/// Flag 0 (NULLS FIRST) before every value, flag 2 (NULLS LAST) after, across runs and splitter cuts.
#[test]
fn null_images_keep_their_placement_through_both_merges() {
    let runs: Vec<Vec<u64>> = (0..6)
        .map(|r| {
            run_flagged(
                &keys_of(r + 11, 700, 9)
                    .into_iter()
                    .map(|k| ([0, 1, 1, 2][k as usize % 4], if k % 4 == 1 { k } else { 0 }))
                    .collect::<Vec<_>>(),
                r,
            )
        })
        .collect();
    let (m, ps) = (resident(), partials(&runs));
    let mut leader = vec![0u64; 1 << 18]; // alloc: Cold
    let bytes = unsafe {
        core::slice::from_raw_parts_mut(leader.as_mut_ptr() as *mut u8, leader.len() * 8)
    };
    let plan = PartitionPlan {
        pbits: 3,
        groups: 0,
        record: RB as u32,
    };
    m.prepare_partitions_in(
        &mut State::new(&mut *bytes, SinkRef::of(&mut Discard)),
        plan,
        &ps,
    )
    .unwrap();
    let region = Region {
        ptr: bytes.as_mut_ptr(),
        len: bytes.len(),
    };
    for part in 0..8 {
        m.merge_partition(region, part, plan, &ps).unwrap();
    }
    m.finish(&mut State::new(bytes, SinkRef::of(&mut Discard)))
        .unwrap();
    check(&leader, &runs);
    let flags: Vec<u64> = (0..runs.iter().map(|v| (v[0] >> 32) as usize).sum())
        .map(|i| leader[SORTRUN_HDR / 8 + i * 3])
        .collect();
    assert!(
        flags.windows(2).all(|w| w[0] <= w[1]) && flags[0] == 0 && flags[flags.len() - 1] == 2,
        "first NULLs, values, last NULLs"
    );
}
