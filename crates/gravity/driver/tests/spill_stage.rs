use gravity_driver::{install_spill_factory, SpillTable, SPILL_STAGE};
use gravity_driver_rig as common;

/// CONVERSION WAVE 2: a stream's stage buffers are charged to the slot's owner as they grow (`StageClaim`) and never past
/// `SPILL_STAGE` each; a whole part put at once is written as it is, a flush gives every buffer back.
#[test]
fn wave2_a_streams_stage_is_charged_to_its_slot_owner_and_never_passes_its_bound() {
    const PROC: u32 = 4070;
    const BITS: u8 = 5;
    const STAGE: i64 = SPILL_STAGE as i64;
    install_spill_factory(&common::MEM_SPILL);
    let (small, after_whole, most, back, flushed, after_drop) = std::thread::spawn(|| {
        memledger::bind_backend(PROC, 9000 + PROC);
        memledger::statement_begin();
        let stmt = memledger::charge::context().0;
        let o = memledger::charge::op_begin(stmt, memledger::Kind::HashBuild as u32, 0);
        let held = || memledger::charge::usage(o).held;
        let mut t = SpillTable::with_slots(1);
        t.begin_life(0);
        t.set_owner(0, Some(o));
        t.stage_put(0, 0, BITS, 3, &[1u8; 100]).unwrap();
        let small = held();
        t.stage_put(0, 0, BITS, 4, &vec![2u8; 1 << 20]).unwrap();
        let after_whole = held();
        // rows of 100 bytes, five stages' worth: an epoch each time the next row does not fit
        let rows = 5 * STAGE as usize / 100;
        let mut most = 0;
        for r in 0..rows {
            t.stage_put(0, 0, BITS, 5, &[r as u8; 100]).unwrap();
            most = most.max(held() - after_whole);
        }
        t.stage_flush(0, 0, BITS).unwrap();
        let flushed = held();
        let mut back = Vec::new();
        let mut r = t.open_stored(0, 0, 5).unwrap().expect("the rows' part");
        let mut b = [0u8; 4096];
        while let n @ 1.. = r.read(&mut b).unwrap() {
            back.extend_from_slice(&b[..n]);
        }
        drop(r);
        let back = back.len() == rows * 100
            && back
                .chunks(100)
                .enumerate()
                .all(|(r, c)| c.iter().all(|&x| x == r as u8));
        t.set_owner(0, None);
        drop(t);
        let after_drop = held();
        memledger::charge::op_end(o);
        let _ = memledger::statement_end();
        memledger::unbind_backend();
        (small, after_whole, most, back, flushed, after_drop)
    })
    .join()
    .unwrap();
    assert!(
        small >= 100,
        "a staged put's buffer is the owner's: {small}"
    );
    assert_eq!(after_whole, small, "a whole 1 MiB part put is not staged");
    assert!(
        most <= STAGE,
        "a stage's capacity stays within its bound: {most}"
    );
    assert!(back, "the rows come back in their order");
    assert_eq!(flushed, 0, "a flush gives the stages back");
    assert_eq!(after_drop, 0, "the life's end gives the stage bytes back");
}
