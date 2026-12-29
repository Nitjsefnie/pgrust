use super::*;

/// Run `v`'s rows from its middle on before the ones ahead of them, each piece then put in order.
fn in_pieces(mut v: Vec<u64>, rb: usize) -> Vec<u64> {
    // SAFETY: the vector holds a sealed run.
    let r = unsafe { &mut *(v.as_mut_ptr() as *mut SortRun) };
    let (len, step) = (r.len as usize, r.piece() as usize);
    assert!(step < len, "more than one piece");
    r.pad[2] |= SORTRUN_PIECES;
    let rows = &mut v[SORTRUN_HDR / 8..][..len * rb / 8];
    let mut taken: Vec<Vec<u64>> = rows.chunks(rb / 8).map(|x| x.to_vec()).collect(); // alloc: Cold
    for (i, t) in taken.iter_mut().enumerate() {
        t.push(i as u64); // where it stood, for its copy's distance
    }
    taken.rotate_left(len / 2);
    for piece in taken.chunks_mut(step) {
        piece.sort_by_key(|t| (t[0], t[1], t[rb / 8]));
    }
    for (i, (to, from)) in rows.chunks_mut(rb / 8).zip(&taken).enumerate() {
        to.copy_from_slice(&from[..rb / 8]);
        if rb == VRB && to[2] as u32 != 0 {
            let off = (to[2] >> 32) as i64 + (from[rb / 8] as i64 - i as i64) * rb as i64;
            to[2] = to[2] & 0xffff_ffff | (off as u64) << 32;
        }
    }
    v
}

#[test]
fn runs_in_pieces_merge_as_runs() {
    const ROWS: usize = 120_000;
    let runs: Vec<Vec<u64>> = (0..2)
        .map(|r| in_pieces(run(&keys_of(r + 5, ROWS, 1 << 40), r), RB))
        .chain([run(&keys_of(9, 700, 1 << 40), 9)])
        .collect();
    let ts: Vec<Vec<Vec<u8>>> = (0..2).map(|r| texts(r + 3, ROWS)).collect();
    let vruns: Vec<Vec<u64>> = ts
        .iter()
        .enumerate()
        .map(|(i, t)| in_pieces(vrun(t, i as u64), VRB))
        .collect();
    for (m, runs, rb) in [(resident(), &runs, RB), (var_resident(), &vruns, VRB)] {
        for on_leader in [true, false] {
            let ps = partials(runs);
            let mut leader = vec![0u64; runs.iter().map(|v| v.len()).sum::<usize>() + 64]; // alloc: Cold
            let bytes = unsafe {
                core::slice::from_raw_parts_mut(leader.as_mut_ptr() as *mut u8, leader.len() * 8)
            };
            if on_leader {
                for p in &ps {
                    m.merge_into(&mut State::new(&mut [], SinkRef::of(&mut Discard)), *p)
                        .unwrap();
                }
            } else {
                let plan = PartitionPlan {
                    pbits: 3,
                    groups: 0,
                    record: rb as u32,
                };
                m.prepare_partitions_in(
                    &mut State::new(&mut *bytes, SinkRef::of(&mut Discard)),
                    plan,
                    &ps,
                )
                .unwrap();
                for v in runs.iter().filter(|_| m.prepares_partials()) {
                    m.prepare_partial(
                        Region {
                            ptr: v.as_ptr() as *mut u8,
                            len: v.len() * 8,
                        },
                        plan,
                    )
                    .unwrap();
                }
                for part in 0..8 {
                    m.merge_partition(
                        Region {
                            ptr: bytes.as_mut_ptr(),
                            len: bytes.len(),
                        },
                        part,
                        plan,
                        &ps,
                    )
                    .unwrap();
                }
            }
            m.finish(&mut State::new(bytes, SinkRef::of(&mut Discard)))
                .unwrap();
            if rb == RB {
                check(&leader, runs)
            } else {
                vcheck(&leader, &ts)
            }
        }
    }
}
