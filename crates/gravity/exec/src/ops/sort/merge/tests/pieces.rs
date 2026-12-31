use super::*;
use gravity_abi::breaker::SORTRUN_COPIES_IN_ORDER;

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

/// The copies of run `v`'s pieces laid in their rows' order.
fn laid(mut v: Vec<u64>) -> Vec<u64> {
    // SAFETY: the vector holds a sealed var run in pieces.
    unsafe {
        let r = &mut *(v.as_mut_ptr() as *mut SortRun);
        r.pad[2] |= SORTRUN_COPIES_IN_ORDER;
        let (len, step) = (r.len as usize, r.piece() as usize);
        let mut top =
            r.rows_ptr() as usize + r.cap as usize * VRB - raw::copy_bytes(r.rows_ptr() as usize);
        let copies: Vec<(*mut u32, Vec<u8>)> = (0..len)
            .map(|i| r.row(i).add(16) as *mut u32)
            .map(|s| {
                (
                    s,
                    (s as *const u8).add(*s.add(1) as usize),
                    (*s).next_multiple_of(8).max(16),
                )
            })
            .map(|(s, at, n)| (s, core::slice::from_raw_parts(at, n as usize).to_vec()))
            .collect(); // alloc: Cold
        for piece in copies.chunks(step) {
            top -= piece.iter().map(|c| c.1.len()).sum::<usize>();
            let mut at = top;
            for (s, copy) in piece {
                core::ptr::copy_nonoverlapping(copy.as_ptr(), at as *mut u8, copy.len());
                *s.add(1) = (at - *s as usize) as u32;
                at += copy.len();
            }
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
        .enumerate()
        .map(|(i, v)| if i == 0 { laid(v) } else { v })
        .collect();
    let (mut given, mut calls) = (0, 0);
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
                    pbits: 8,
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
                for part in 0..256 {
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
                    let region = Region {
                        ptr: bytes.as_mut_ptr(),
                        len: bytes.len(),
                    };
                    m.copied_blocks(region, part, plan, &ps, &mut |at, n| {
                        if rb == VRB {
                            (given, calls) = (given + n, calls + 1);
                            unsafe { core::ptr::write_bytes(at as *mut u8, 0xA5, n) };
                        }
                    });
                }
            }
            m.finish(&mut State::new(bytes, SinkRef::of(&mut Discard)))
                .unwrap();
            if rb == RB {
                check(&leader, runs)
            } else {
                vcheck(&leader, &ts);
                // SAFETY: a sealed run lies at the leader's base.
                let merged = unsafe { &*(leader.as_ptr() as *const SortRun) };
                assert_eq!(merged.pad[2], SORTRUN_COPIES_IN_ORDER);
            }
        }
    }
    let copies = |t: &Vec<u8>| (t.len() + 4).next_multiple_of(8).max(16);
    let first: usize = ts[0].iter().map(copies).sum();
    assert_eq!(
        given,
        2 * ROWS * VRB + first,
        "the rows, and the copies laid in order"
    );
    assert!(
        given / calls >= super::super::give::GIVE_BYTES as usize,
        "several parts at once, by whole pages: {given} bytes in {calls} calls"
    );
}
