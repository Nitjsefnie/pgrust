//! A sorted GroupAggregate with DISTINCT calls absorbs the Sort PostgreSQL put under it (by the group's keys, then the
//! calls' argument) where no row order shows (ops/group/absorb.rs `distinct_key_sort`): the grouped distinct form hashes
//! each group's set either way. Fixtures tests/distinct_presort (their `-- sql:` lines are the statements), from
//! PostgreSQL 18's debug_print_plan: each has that Sort under the group and another over it.
use std::fs;
use std::path::PathBuf;

use gravity_decompose::{corpus, decompose_in, Op, PipelineGraph};
use gravity_program::{Arena, LifeId};
use mcx::MemoryContext;

/// `f` of the fixture's graph.
fn graph<R>(name: &str, f: impl FnOnce(&PipelineGraph<'_>) -> R) -> R {
    let dir: PathBuf = std::env::var_os("CARGO_MANIFEST_DIR").map(Into::into).expect("CARGO_MANIFEST_DIR unset: run under cargo test");
    let path = dir.join("tests/distinct_presort").join(format!("{name}.plan"));
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let ctx = MemoryContext::new("distinct_presort");
    let fx = corpus::load(ctx.mcx(), &text).unwrap_or_else(|e| panic!("{name}: {e}"));
    let arena = Arena::new(1 << 20);
    let g = decompose_in(arena.handle(), fx.stmt, &fx.facts, fx.mcx).unwrap_or_else(|r| panic!("{name}: refused {r}"));
    f(&g)
}

/// The fixture's sorts that are left.
fn sorts(name: &str) -> usize {
    graph(name, |g| g.pipelines.iter().map(|p| p.ops.iter().filter(|op| matches!(op, Op::Sort(_))).count()).sum())
}

#[test]
fn a_presort_no_call_reads_is_absorbed() {
    for name in ["count", "riders", "text_key", "counts", "counts_text"] {
        assert_eq!(sorts(name), 1, "{name}");
    }
}

/// A key whose equal values print apart, a call that shows its rows' order, a call PostgreSQL runs in the Sort's order, and
/// DISTINCT calls one pair set does not hold.
#[test]
fn a_presort_whose_order_shows_stays() {
    for name in ["numeric_key", "collected", "ordered_beside", "volatile", "two_arguments", "host_sorted", "counts_beside_state", "counts_retyped"] {
        assert_eq!(sorts(name), 2, "{name}");
    }
}

/// A SubPlan in the target list that runs pipelines of its own, no Sort above the group: the key Sort closes over the
/// group's emit, and the SubPlan's pipelines come before the one that runs it.
#[test]
fn a_subplan_under_the_key_sort_fills_before_its_reader() {
    graph("subplan", |g| {
        assert!(!g.reruns.is_empty(), "the SubPlan has a set of its own");
        for (i, p) in g.pipelines.iter().enumerate() {
            assert!(p.desc.consumes_from.iter().all(|&LifeId(l)| (l as usize) < i), "p{i} reads {:?}", p.desc.consumes_from);
        }
    });
}
