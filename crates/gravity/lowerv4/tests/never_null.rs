//! Columns that are never NULL have no null flag in a stored row (decompose `facts/notnull.rs`, lowerv4 `Gx::never_null`)
//! nor in a grouping's record. Fixtures: tests/never_null/*.plan.
use gravity_decompose::{corpus, facts::{notnull, number}};
use gravity_lowerv4_it as common;

fn text(name: &str) -> String {
    let p = common::manifest_dir().join(format!("tests/never_null/{name}.plan"));
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn top(name: &str) -> u64 {
    let ctx = mcx::MemoryContext::new("never null");
    let t = text(name);
    let fx = corpus::load(ctx.mcx(), &t).unwrap_or_else(|e| panic!("{name}: {e}"));
    let plan = fx.stmt.planTree.and_then(|n| n.as_plan()).expect("a plan");
    notnull::columns(fx.stmt, &fx.facts, &plan.targetlist)
}

#[test]
fn a_count_and_a_row_number_are_never_null_until_a_node_may_null_them() {
    assert_eq!(top("inner"), 0b110, "through a join, two WITH scans and a window");
    assert_eq!(top("left"), 0b010, "the far side of an outer join");
    assert_eq!(top("runcond"), 0, "a run condition that has ended leaves no number");
    assert_eq!(top("sets"), 0b010, "a grouping set's missing key");
    assert_eq!(top("merge"), 0b010, "in every arm");
}

/// The null flags read in the program of `name`; `outer`: as if an outer join could null every Var.
fn flags(name: &str, outer: bool) -> usize {
    let mut t = text(name);
    if outer {
        t = t.replace(":varnullingrels (b)", ":varnullingrels (b 1)");
    }
    let l = common::lower_fixture(&t).expect("the fixture decomposes").unwrap_or_else(|e| panic!("{name} refused: {e:?}"));
    let ir = gravity_ir::text::print_program(&l.ir);
    ir.lines().filter(|l| l.contains("(loadz i8 ") || l.contains("(icmp ne ")).count()
}

#[test]
fn a_stored_column_that_is_never_null_has_no_flag_read() {
    for name in ["inner", "left", "merge"] {
        let (with, without) = (flags(name, false), flags(name, true));
        println!("{name}: {with} flags read, {without} without the rule");
        assert!(with < without, "{name}: {with} flags read, {without} without the rule");
    }
    assert_eq!(flags("runcond", false), flags("runcond", true));
}

/// Each column's declared `(precision, scale)`.
fn numbers(name: &str) -> Vec<Option<(u16, i16)>> {
    let ctx = mcx::MemoryContext::new("numbers");
    let t = text(name);
    let fx = corpus::load(ctx.mcx(), &t).unwrap_or_else(|e| panic!("{name}: {e}"));
    let cols = &fx.stmt.planTree.and_then(|n| n.as_plan()).expect("a plan").targetlist;
    let of = |c| number::number(fx.stmt, &fx.facts, cols, c).map(|n| (n.precision, n.scale));
    (0..cols.len()).map(of).collect()
}

#[test]
fn a_number_has_its_column_s_scale_where_every_arm_declares_it() {
    let two = Some((15, 2));
    // an int4, two numerics that fit a word, one of no scale, one too wide, a computed one, the third key
    assert_eq!(numbers("number-sort"), [None, two, Some((10, 3)), None, None, None, None]);
    assert_eq!(numbers("number-merge"), [None, None, two]);
    assert_eq!(numbers("number-union"), [None, None], "two scales");
}

/// The bytes of a row in each sort's run.
fn widths(name: &str) -> Vec<u32> {
    let l = common::lower_fixture(&text(name)).expect("the fixture decomposes").unwrap_or_else(|e| panic!("{name} refused: {e:?}"));
    l.descs.pipelines.iter().map(|p| p.store_row_bytes).filter(|&n| n > 0).collect()
}

/// A merge join and a union read both sorts' rows by one form: those keep a pair a key.
#[test]
fn only_a_sort_read_by_its_columns_alone_packs_its_row() {
    assert_eq!(widths("number-sort"), [88]);
    assert_eq!(widths("number-merge"), [64, 64]);
    assert_eq!(widths("number-union"), [64, 64]);
}

#[test]
fn a_later_arm_runs_after_rows_have_left() {
    let ctx = mcx::MemoryContext::new("before rows");
    let t = text("number-union");
    let fx = corpus::load(ctx.mcx(), &t).unwrap_or_else(|e| panic!("{e}"));
    let sort = fx.stmt.planTree.and_then(|n| n.as_plan()).expect("a sort");
    let arms = &sort.lefttree.and_then(|n| n.as_append()).expect("an append").appendplans;
    let before = |n: types_nodes::Node<'_>| number::before_rows(fx.stmt, &n.as_plan().expect("a plan").targetlist);
    assert_eq!(arms.iter().map(before).collect::<Vec<_>>(), [true, false]);
}

fn length(name: &str, outer: bool) -> usize {
    let mut t = text(name);
    if outer {
        t = t.replace(":varnullingrels (b)", ":varnullingrels (b 1)");
    }
    let l = common::lower_fixture(&t).expect("the fixture decomposes").unwrap_or_else(|e| panic!("{name} refused: {e:?}"));
    gravity_ir::text::print_program(&l.ir).lines().count()
}

#[test]
fn a_grouping_by_never_null_columns_of_a_join_keeps_no_null_flags() {
    let (with, without) = (length("group_join", false), length("group_join", true));
    println!("group_join: {with} lines, {without} without the rule");
    assert!(with < without, "{with} lines, {without} without the rule");
    assert_eq!(length("group_left", false), length("group_left", true), "a key of an outer join's far side may be NULL");
    assert_eq!(length("group_nullable", false), length("group_nullable", true), "a nullable key read from a place where the join's own row has a NOT NULL column");
}
