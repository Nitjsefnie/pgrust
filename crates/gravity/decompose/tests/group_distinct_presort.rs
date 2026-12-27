//! A sorted GroupAggregate with DISTINCT calls absorbs the Sort PostgreSQL put under it (by the group's keys, then the
//! calls' argument) where no row order shows (ops/group/absorb.rs `distinct_key_sort`): the grouped distinct form hashes
//! each group's set either way. Fixtures tests/distinct_presort (their `-- sql:` lines are the statements), from
//! PostgreSQL 18's debug_print_plan: each has that Sort under the group and another over it.
use std::fs;
use std::path::PathBuf;

use gravity_decompose::{corpus, decompose_in, Op};
use gravity_program::Arena;
use mcx::MemoryContext;

/// The fixture's sorts that are left.
fn sorts(name: &str) -> usize {
    let dir: PathBuf = std::env::var_os("CARGO_MANIFEST_DIR").map(Into::into).expect("CARGO_MANIFEST_DIR unset: run under cargo test");
    let path = dir.join("tests/distinct_presort").join(format!("{name}.plan"));
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let ctx = MemoryContext::new("distinct_presort");
    let fx = corpus::load(ctx.mcx(), &text).unwrap_or_else(|e| panic!("{name}: {e}"));
    let arena = Arena::new(1 << 20);
    let g = decompose_in(arena.handle(), fx.stmt, &fx.facts, fx.mcx).unwrap_or_else(|r| panic!("{name}: refused {r}"));
    g.pipelines.iter().map(|p| p.ops.iter().filter(|op| matches!(op, Op::Sort(_))).count()).sum()
}

#[test]
fn a_presort_no_call_reads_is_absorbed() {
    for name in ["count", "riders", "text_key"] {
        assert_eq!(sorts(name), 1, "{name}");
    }
}

/// A key whose equal values print apart, a call that shows its rows' order, a call PostgreSQL runs in the Sort's order, and
/// DISTINCT calls one pair set does not hold (two arguments, a text extremum: folded host-sorted at the group's end).
#[test]
fn a_presort_whose_order_shows_stays() {
    for name in ["numeric_key", "collected", "ordered_beside", "volatile", "two_arguments", "host_sorted"] {
        assert_eq!(sorts(name), 2, "{name}");
    }
}
