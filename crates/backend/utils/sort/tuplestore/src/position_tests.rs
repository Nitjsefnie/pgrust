use ::types_slot::{TupleSlotKind, EXEC_FLAG_BACKWARD};

use crate::tests::spill::{enter_datadir, setup};
use crate::tests::{int4_desc, leaked_mcx, put_i32, read_i32};
use crate::Tuplestore;

/// Every row by its number, forward and backward, in memory (64 MiB) and in a file (64 KiB).
#[test]
fn a_row_is_found_by_its_number() {
    setup();
    let (_cwd, _dir) = enter_datadir("seek");
    let mcx = leaked_mcx();
    let desc = int4_desc(mcx, 1);
    let mut slot =
        exectuples::make_tuple_table_slot(mcx, TupleSlotKind::MinimalTuple, Some(desc.clone()));
    for kbytes in [65_536, 64] {
        let mut ts = Tuplestore::begin_heap(false, false, kbytes);
        ts.set_eflags(EXEC_FLAG_BACKWARD).unwrap();
        for v in 0..5_000 {
            put_i32(&mut ts, &desc, v);
        }
        assert_eq!(ts.in_memory(), kbytes > 64);
        for row in [4_000, 10, 11, 4_999, 0, 2_500] {
            assert!(ts.seek(row).unwrap());
            assert_eq!(ts.tell(), row);
            assert!(ts.gettupleslot(true, false, &mut slot, mcx).unwrap());
            assert_eq!(i64::from(read_i32(&mut slot)), row);
        }
        // Past the last row, then at EOF: only the second counts as the end.
        assert!(ts.seek(5_000).unwrap() && !ts.ateof());
        assert!(ts.seek(5_001).unwrap() && ts.ateof());
        assert!(!ts.seek(5_002).unwrap() && !ts.seek(-1).unwrap());
        assert_eq!(ts.tell(), 5_001);
        // From EOF the first step back is onto the last row.
        assert!(ts.skiptuples(2, false).unwrap());
        assert_eq!(ts.tell(), 4_999);
        exectuples::exec_clear_tuple(&mut slot, mcx);
        ts.end();
    }
}

/// A trim keeps the numbers of the rows left, takes the row before the reader too, and frees that one only at the next.
#[test]
fn a_trim_keeps_the_numbers_and_the_row_a_slot_borrows() {
    setup();
    let (_cwd, _dir) = enter_datadir("seek-trim");
    let mcx = leaked_mcx();
    let desc = int4_desc(mcx, 1);
    let mut slot =
        exectuples::make_tuple_table_slot(mcx, TupleSlotKind::MinimalTuple, Some(desc.clone()));
    let mut ts = Tuplestore::begin_heap(false, false, 64);
    ts.set_eflags(EXEC_FLAG_BACKWARD).unwrap();
    for v in 0..100 {
        put_i32(&mut ts, &desc, v);
    }
    for row in [5, 60] {
        assert!(ts.seek(row).unwrap());
        assert!(ts.gettupleslot(true, false, &mut slot, mcx).unwrap());
        ts.trim();
        assert_eq!(i64::from(read_i32(&mut slot)), row);
        assert!(!ts.seek(row).unwrap());
        assert_eq!(ts.tell(), row + 1);
    }
    for v in 100..5_000 {
        put_i32(&mut ts, &desc, v);
    }
    assert!(!ts.in_memory());
    assert!(!ts.seek(60).unwrap() && ts.seek(3_000).unwrap() && ts.seek(61).unwrap());
    assert!(ts.gettupleslot(true, false, &mut slot, mcx).unwrap());
    assert_eq!(read_i32(&mut slot), 61);
    exectuples::exec_clear_tuple(&mut slot, mcx);
    ts.end();
}

/// While a file is read, pointer 0's position is the file's: a pointer made then takes it from there.
#[test]
fn a_pointer_made_while_a_file_is_read_starts_at_pointer_zero() {
    setup();
    let (_cwd, _dir) = enter_datadir("seek-alloc");
    let mcx = leaked_mcx();
    let desc = int4_desc(mcx, 1);
    let mut slot =
        exectuples::make_tuple_table_slot(mcx, TupleSlotKind::MinimalTuple, Some(desc.clone()));
    let mut ts = Tuplestore::begin_heap(false, false, 64);
    for v in 0..5_000 {
        put_i32(&mut ts, &desc, v);
    }
    assert!(ts.skiptuples(1_000, true).unwrap());
    let made = ts.alloc_read_pointer(0).unwrap();
    ts.select_read_pointer(made).unwrap();
    assert!(ts.gettupleslot(true, false, &mut slot, mcx).unwrap());
    assert_eq!(read_i32(&mut slot), 1_000);
    exectuples::exec_clear_tuple(&mut slot, mcx);
    ts.end();
}
