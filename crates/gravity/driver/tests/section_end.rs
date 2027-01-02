use gravity_driver_rig as common;

use common::*;
use gravity_abi::MorselRange;
use gravity_driver::{Entry, Grant};
use gravity_program::{Generation, Handle, PlanKey};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

/// The call that ends a worker's share reads no row, whatever its source makes of the empty range.
#[test]
fn a_section_end_reads_no_row_of_any_source() {
    let table = RangeTable::new(24, 10);
    let mut derive = FakeDerive::ranges(table.clone());
    let (program, flag) = (Arc::new(p_count(4)), AtomicU8::new(0));
    let (mut entry, mut sink) = (Entry::new(2), LegSink::new());
    let mut b = binding(&[100], &[0], &mut sink, &flag);
    let key = PlanKey {
        handle: Handle(1),
        generation: Generation(1),
    };
    let room = lease(Grant::of(8 << 20));
    let mut exec = entry
        .start(Some(key), &program, &mut derive, &mut b, room)
        .unwrap();
    let open = entry
        .open_section(&mut exec, &b, &mut derive, 0, 2)
        .unwrap();
    for (o, lo) in [(0, 0), (1, 12)] {
        open.run_claim(o, MorselRange::new(lo, lo + 12)).unwrap();
    }
    table.whole.store(true, Ordering::Relaxed);
    for o in 0..2 {
        open.run_claim(o, MorselRange::SECTION_END).unwrap();
    }
    entry
        .close_section(open, &mut b, &CountMerge, true)
        .unwrap();
    entry.run_to_end(&mut exec, &mut b).unwrap();
    entry.end(exec, true);
    assert_eq!(sink.sorted(), [[100, (0..100).sum::<u64>()]]);
}
