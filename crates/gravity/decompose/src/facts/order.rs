//! Whether an aggregate call folds to a result PostgreSQL accepts in any input row order (`order_free`), and the
//! narrower reading of a sorted group that drops its key Sort (`absorb_free`: less the classes whose result can still
//! show the Sort's order). Lowerv4 has copies of the rule: graph.rs `order_free`, ops/agg/trans/args.rs
//! `order_free_ref`, ops/hashjoin/drain/spool_admit.rs `order_free_class`, `Class::order_sensitive`.
//!
//! What is free:
//!
//! - A float4 / float8 sum, average or variance, and money and interval sums and averages. Their overflow is raised by
//!   partial sums (1e308 + 1e308 - 1e308 raises in that order only), and an error may come only where PostgreSQL raises, so
//!   they are free only where a raise re-runs the statement in plan order (`effects::licence`, `Departure::Ahead`). In that
//!   run (`effects::denying`) and in a statement that acts, which no re-run can repeat (`lowering`), they keep the order.
//! - A float fold out of PostgreSQL's order raises (`rechecked`) wherever some order of the finite inputs would overflow, a
//!   NaN met first or not: PostgreSQL gives NaN where it meets the NaN first and the overflow otherwise, and only the
//!   plan-order run knows which.
//! - min / max of every type: any type-equal member will do (-0 / 0, 1.0 / 1.00, bpchar's trailing blanks, a
//!   nondeterministic collation's equal strings).
//! - range_agg, whose multirange is canonical.
//! - Ordered-set and hypothetical-set aggregates, unless DISTINCT: they sort their own input.
//!
//! Collections (array / string / json / xml), user aggregates and a normal call with its own ORDER BY (its ties are
//! broken by input order) or DISTINCT keep the order. A split call (partial / final) is not decided here.
use core::cell::Cell;

use types_nodes::plannodes::Agg;
use types_nodes::primnodes::Aggref;
use types_nodes::Node;

use crate::ops::shared::agg_class::{Class, Collect, Ext, Mods, Split};
use crate::walk::Builder;

/// No modifier at all.
const SIMPLE: Mods = Mods { distinct: 0, order: 0, filter: false, direct: 0, split: Split::Simple, star: false };

/// Whether a sort or DISTINCT clause's ordering operator (`SortGroupClause.sortop`) orders by its input type's default
/// btree family (`Facts::op_dir`): equal under the clause's `eqop` is then equal under the type's own comparator. No
/// sortop (a hashed DISTINCT) and any other family's operator are not.
pub fn default_order(f: &dyn crate::catalog::Facts, sortop: u32) -> bool {
    sortop != 0 && f.key(crate::catalog::KeyReq::sort(sortop)).is_some_and(|o| o.default_family)
}

pub fn order_free(c: Class, m: &Mods) -> bool {
    if m.distinct != 0 || m.split != Split::Simple {
        return false;
    }
    match c {
        Class::OrderedSet(_) | Class::Hypothetical(_) => true,
        _ if m.order != 0 => false,
        Class::Collect(Collect::Range) => true,
        Class::Collect(_) | Class::User => false,
        Class::SumF32 | Class::SumF64 | Class::AvgF64 | Class::Stat3F64(_) | Class::Stat6F64(_) | Class::SumMoney | Class::SumInterval | Class::AvgInterval => !plan_order(),
        // a bit string AND / OR / XOR gives the same string in any order and raises iff two lengths differ; which
        // row's error comes first is the input order's (`raises_by_order`)
        Class::BitVar(_) => !plan_order(),
        Class::CountStar | Class::CountAny | Class::CountPair => true,
        Class::SumI64 | Class::SumI128 | Class::SumNum => true,
        Class::AvgI128 | Class::AvgNum => true,
        Class::Stat3I128(_) | Class::Stat3Num(_) => true,
        Class::Min(_) | Class::Max(_) | Class::BoolAnd | Class::BoolOr | Class::BitI64(_) => true,
    }
}

/// Whether call class `c`, its modifiers aside, folds to one result in any row order of a group whose key Sort the
/// group drops, so that no reader of the group sees the Sort's order. `bytes_eq` answers whether the call's input
/// collation compares by bytes (asked for text and bytea extrema only).
pub fn absorb_free(c: Class, bytes_eq: impl FnOnce() -> bool) -> bool {
    order_free(c, &SIMPLE) && !absorb_keeps(c, bytes_eq)
}

/// Where the absorb keeps the Sort that `order_free` frees: a float fold (its last digits follow the partial sums'
/// order) and a min / max whose equal members can print apart; the statistics, range_agg, ordered-set and hypothetical
/// calls for want of a test that shows them free. A class leaves this list with such a test.
fn absorb_keeps(c: Class, bytes_eq: impl FnOnce() -> bool) -> bool {
    match c {
        Class::Min(e) | Class::Max(e) => match e {
            Ext::Int | Ext::U64 | Ext::Tid => false,
            Ext::Text | Ext::Bytes => !bytes_eq(),
            Ext::F64 | Ext::Num | Ext::Opaque => true,
        },
        Class::SumF32 | Class::SumF64 | Class::AvgF64 | Class::Stat3F64(_) | Class::Stat6F64(_) => true,
        Class::CountPair | Class::Stat3I128(_) | Class::Stat3Num(_) => true,
        Class::Collect(_) | Class::OrderedSet(_) | Class::Hypothetical(_) => true,
        _ => false,
    }
}

/// Whether every aggregate call in sorted aggregate `a`'s lists is `call_order_free` and the aggregate is not split.
pub fn absorb_order_free<'p>(b: &Builder<'p, '_>, a: &'p Agg<'p>) -> bool {
    if a.aggsplit != 0 {
        return false;
    }
    a.plan.targetlist.iter().chain(a.plan.qual.iter()).all(|n| calls_order_free(b, a, n))
}

/// Every aggregate call of `a` within `x` is `call_order_free` or a percentile kept as its values (`value_listed`); a
/// node the walk cannot see into could hide one: false.
fn calls_order_free<'p>(b: &Builder<'p, '_>, a: &Agg<'p>, x: Node<'p>) -> bool {
    crate::walk::stack_check(); // D3748
    if let Some(r) = x.as_aggref() {
        if a.numCols > 0 && value_listed(b, r) {
            // its ORDER BY clause is no node the walk knows, and holds no call
            return r.args.iter().chain(r.aggfilter).all(|k| calls_order_free(b, a, k));
        }
        if !call_order_free(b, r) {
            return false;
        }
    }
    let mut free = true;
    let known = crate::expr::kids(x, &mut |k| free &= calls_order_free(b, a, k));
    free && known
}

/// Whether `child`, a plan child (`lefttree` / `righttree`) of `parent` (the node whose mapping runs, `free` its own
/// `order_free`), may hand its rows up in any order: under an aggregate whose every call folds the same in any order,
/// a hash table's build, or a full Sort (PostgreSQL's tuplesort is unstable, so ties are free); and, when the parent's
/// own rows may come in any order, through a hash join, a Material, a Result and a nested loop's outer. Everything
/// else keeps the child's order; an incremental sort too, since it reads its presorted prefix.
pub fn order_free_under<'p>(b: &Builder<'p, '_>, parent: Option<Node<'p>>, child: Node<'p>, free: bool) -> bool {
    use types_nodes::NodeTag::*;
    let Some(p) = parent else { return false };
    // an InitPlan's or a SubPlan's root mapped under the node is no child of its rows
    let tree = p.as_plan().is_some_and(|pp| [pp.lefttree, pp.righttree].iter().flatten().any(|c| c.as_plan().zip(child.as_plan()).is_some_and(|(x, y)| core::ptr::eq(x, y))));
    if !tree {
        return false;
    }
    match p.node_tag() {
        T_Agg => p.as_agg().is_some_and(|a| matches!(a.aggstrategy, crate::ops::shared::agg::AGG_PLAIN | crate::ops::shared::agg::AGG_HASHED) && absorb_order_free(b, a)),
        T_Hash => true,
        T_Sort => {
            fires::fire("order.free.sort"); // shapecheck fire signal: a full Sort's child is order-free
            true
        }
        T_HashJoin | T_Material | T_Result => free,
        T_NestLoop => {
            let outer = free && p.as_plan().and_then(|pp| pp.lefttree).and_then(|o| o.as_plan()).zip(child.as_plan()).is_some_and(|(o, c)| core::ptr::eq(o, c));
            if outer {
                fires::fire("order.free.nl_outer"); // shapecheck fire signal: a free nested loop's outer is order-free
            }
            outer
        }
        _ => false,
    }
}

/// `order_free_under` with a hash join's build input free too, for the merge mark alone (`map_seq_scan`). A Hash's
/// rows reach its join only through the bucket chains, so its input order shows only as each probe row's within-key
/// match order, and only where `chain_order::visible` says so. The Hash's input is mapped with the join as `parent`,
/// so the Hash arm of `order_free_under` never sees it. `free` is the parent's own `merge_free`, `order_free` the
/// child's `order_free`.
pub fn merge_free_under<'p>(b: &Builder<'p, '_>, parent: Option<Node<'p>>, child: Node<'p>, free: bool, order_free: bool) -> bool {
    if order_free {
        return true;
    }
    let Some(p) = parent else { return false };
    if let Some(hj) = p.as_hash_join() {
        let build = hj.join.plan.righttree.and_then(|h| h.as_hash()).and_then(|h| h.plan.lefttree);
        if build.and_then(|c| c.as_plan()).zip(child.as_plan()).is_some_and(|(x, y)| core::ptr::eq(x, y)) {
            // off by default (`+scan.mergefree.build`): a small one-part dimension read as a hash build input is
            // cheaper as one leader merge than as a wide scan with a parallel build
            let free = b.facts.scan_mergefree_build() && !crate::facts::chain_order::visible(b, hj);
            if free {
                fires::fire("order.free.build"); // shapecheck fire signal (D4568): a hash build's input order is free
            }
            return free;
        }
    }
    free && order_free_under(b, parent, child, free)
}

/// Whether nothing above `child`, a plan child of `parent`, shows the order of its rows: `order_free`, and the rows an
/// UPDATE or DELETE writes with no RETURNING list, no user trigger and no call that acts (a nextval numbers the rows
/// as they come), through a subquery scan and what `order_free_under` passes on. Which of several joined rows an
/// UPDATE takes, PostgreSQL leaves open. `unordered`: `parent`'s own.
pub fn unordered_under<'p>(b: &Builder<'p, '_>, parent: Option<Node<'p>>, child: Node<'p>, unordered: bool, order_free: bool) -> bool {
    use gravity_program::Cmd;
    use types_nodes::nodes_enums::CmdType;
    let Some(p) = parent.filter(|_| !order_free) else { return order_free };
    if let Some(s) = p.as_subquery_scan() {
        return unordered && s.subplan.and_then(|c| c.as_plan()).zip(child.as_plan()).is_some_and(|(x, y)| core::ptr::eq(x, y));
    }
    let Some(mt) = p.as_modify_table() else { return unordered && order_free_under(b, parent, child, true) };
    let cmd = match mt.operation {
        CmdType::CMD_UPDATE => Cmd::Update,
        CmdType::CMD_DELETE => Cmd::Delete,
        _ => return false,
    };
    let quiet = |rti: i32| {
        b.stmt.rtable.nth(rti as usize - 1).as_range_tbl_entry().is_some_and(|r| {
            let t = b.facts.trig_ext(r.relid);
            t.known && t.user & crate::ops::modifytable::trig_facts::cmd_bits(cmd) == 0
        })
    };
    mt.returningLists.is_nil() && mt.resultRelations.iter().all(quiet) && !crate::effects::of_plan(&crate::effects::Cx::new(b.stmt, b.facts, b.arena), child).acts
}

/// One call with no DISTINCT, ORDER BY or direct argument whose class is `absorb_free`.
pub(crate) fn call_order_free(b: &Builder<'_, '_>, r: &Aggref<'_>) -> bool {
    r.agglevelsup == 0 && r.aggorder.is_nil() && r.aggdistinct.is_nil() && r.aggdirectargs.is_nil() && class_absorb_free(b, r)
}

/// percentile_cont(float8) WITHIN GROUP (ORDER BY float8, ascending) at one constant fraction: its answer is the
/// group's values' alone, so a group that hashes its rows keeps them as a list in its record (road `agg.value_list`)
/// and needs no Sort. A group without keys has no record: the caller asks for `numCols > 0`.
pub(crate) fn value_listed(b: &Builder<'_, '_>, r: &Aggref<'_>) -> bool {
    const PERCENTILE_CONT_FLOAT8: u32 = 3974;
    const FLOAT8_LT: u32 = 672;
    r.aggfnoid == PERCENTILE_CONT_FLOAT8
        && (r.agglevelsup, r.aggsplit, r.args.len(), r.aggorder.len(), r.aggdirectargs.len()) == (0, 0, 1, 1, 1)
        && r.aggdistinct.is_nil()
        && r.aggorder.nth(0).as_sort_group_clause().is_some_and(|c| c.sortop == FLOAT8_LT)
        && r.aggdirectargs.nth(0).as_const().is_some_and(|c| !c.constisnull)
        && b.facts.default_on_road_on(crate::ops::shared::agg::VALUE_LIST_ROAD)
}

/// A DISTINCT call with no ORDER BY or direct argument whose distinct set folds the same in any row order: a count, or
/// an `absorb_free` class over arguments whose equal values are one value (absorb.rs `same_when_equal`), so that which
/// of two equal values survives cannot show.
pub(crate) fn distinct_order_free(b: &Builder<'_, '_>, r: &Aggref<'_>) -> bool {
    if r.agglevelsup != 0 || r.aggdistinct.is_nil() || !r.aggorder.is_nil() || !r.aggdirectargs.is_nil() {
        return false;
    }
    let Some(row) = crate::ops::agg::trans::table::row(r.aggfnoid) else { return false };
    if matches!(row.class, Class::CountAny) {
        return true;
    }
    class_absorb_free(b, r)
        && r.args.iter().all(|t| {
            let Some(e) = t.as_target_entry().map(|t| t.expr) else { return false };
            let typmod = e.as_var().map_or(-1, |v| v.vartypmod);
            crate::catalog::expr_type::type_of(e).is_some_and(|ty| crate::ops::group::absorb::same_when_equal(b, ty, typmod, r.inputcollid))
        })
}

fn class_absorb_free(b: &Builder<'_, '_>, r: &Aggref<'_>) -> bool {
    let Some(row) = crate::ops::agg::trans::table::row(r.aggfnoid) else { return false };
    absorb_free(row.class, || r.inputcollid == 0 || b.facts.coll(r.inputcollid).bytes_eq)
}

/// Whether PostgreSQL presorted an aggregate of group `g`: a Sort under the Agg feeds its input in that call's order,
/// so the group's first input row is that Sort's first.
pub fn presorted(g: &crate::ops::shared::agg::GroupDecl<'_>) -> bool {
    g.aggs.iter().any(|d| presorted_call(d))
}

/// Whether the planner put a Sort under the Agg in call `d`'s DISTINCT / ORDER BY order (`aggpresorted`), so that the
/// call skips its own sort.
pub fn presorted_call(d: &crate::ops::shared::agg::AggDecl<'_>) -> bool {
    d.node.as_aggref().is_some_and(|r| r.aggpresorted)
}

/// The licence for the folds `order_free` frees by `raises_by_order`: an error the statement of graph `g` raises
/// before any row left re-runs it in plan order, so an overflow only Gravity's order meets is never the statement's.
/// Denied (the statement acts), its lowering keeps the fold in plan order (`lowering`).
pub fn license_raising(g: &mut crate::graph::PipelineGraph<'_>) {
    use crate::effects::{licence, Departure, Effects};
    let free = |d: &crate::ops::shared::agg::AggDecl<'_>| crate::effects::raises_by_order(d.class) && order_free(d.class, &d.mods);
    // a stream over a feed in PostgreSQL's order folds in plan order (`in_order_scope`): no licence for its calls
    let streams = g.streams.iter().filter(|x| !g.in_order.contains(&x.node_id));
    // an order-key extreme raises on a value past its key wherever it meets one (ops/agg `held_whole`)
    let keyed = |d: &crate::ops::shared::agg::AggDecl<'_>| matches!(d.reg, crate::ops::shared::agg::Register::MinNumDyn | crate::ops::shared::agg::Register::MaxNumDyn);
    let any = g.groups.iter().chain(streams).any(|x| x.aggs.iter().any(free)) || g.groups.iter().any(|x| x.aggs.iter().any(keyed));
    if let (true, Ok(l)) = (any, licence(Effects { acts: g.acts, ..Effects::RAISES }, Departure::Ahead)) {
        g.licensed(&l);
    }
}

/// `f`, the lowering of graph `g`: a fold `raises_by_order` keeps PostgreSQL's order in it when `g` acts (a write, a
/// row lock, a VOLATILE call), and `rechecked` answers whether `g` carries the recheck licence. Restored when `f`
/// returns or unwinds.
pub fn lowering<T>(g: &crate::graph::PipelineGraph<'_>, f: impl FnOnce() -> T) -> T {
    crate::effects::lowering(g.acts, g.recheck, f)
}

/// Whether folds `raises_by_order` keep PostgreSQL's order here; a float average then raises its overflow at the row,
/// as `float8_accum` does.
pub fn plan_order() -> bool {
    crate::effects::denying() || crate::effects::statement_acts() || IN_ORDER.with(Cell::get)
}

/// Whether a raise here re-runs the statement in plan order. A fold `raises_by_order` then raises wherever some input
/// order could overflow.
pub fn rechecked() -> bool {
    !crate::effects::denying() && crate::effects::statement_rechecks() && !IN_ORDER.with(Cell::get)
}

leader_tls::leader_tls! {
    thread_local! {
        static IN_ORDER: Cell<bool> = const { Cell::new(false) };
    }
}

/// `f`, the lowering of a streamed group's step. With `on` (the feed hands the group PostgreSQL's row order, ties too)
/// its folds `raises_by_order` run in plan order: they raise at the row PostgreSQL raises at and nowhere else, so a
/// row the stream handed on before it is PostgreSQL's too and no re-run is needed. Restored when `f` returns or
/// unwinds.
pub fn in_order_scope<T>(on: bool, f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            IN_ORDER.with(|c| c.set(self.0));
        }
    }
    let _r = Restore(IN_ORDER.with(|c| c.replace(on)));
    f()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::{raises_by_order, scan_raises};
    use crate::ops::shared::agg_class::{Bit, Ext};

    const PLAIN: Mods = Mods { distinct: 0, order: 0, filter: false, direct: 0, split: Split::Simple, star: false };

    #[test]
    fn the_rule() {
        for c in [Class::CountStar, Class::SumNum, Class::Min(Ext::F64), Class::Max(Ext::Text), Class::Min(Ext::Opaque), Class::Collect(Collect::Range)] {
            assert!(order_free(c, &PLAIN), "{c:?}");
        }
        for c in [Class::SumMoney, Class::SumInterval, Class::AvgInterval, Class::SumF64, Class::SumF32, Class::AvgF64, Class::BitVar(Bit::Or), Class::BitVar(Bit::Xor)] {
            assert!(order_free(c, &PLAIN) && raises_by_order(c), "{c:?}: free, its raise re-run in plan order");
            assert!(!crate::effects::deny_all(|| order_free(c, &PLAIN)), "{c:?}: the plan-order run keeps the order");
        }
        let arena = gravity_program::Arena::new(1 << 12);
        let mut g = crate::graph::PipelineGraph::new(arena.handle());
        assert!(!rechecked() && !plan_order(), "outside a lowering: no licence, the free order");
        g.acts = true;
        assert!(lowering(&g, || !order_free(Class::SumF64, &PLAIN) && plan_order() && !rechecked()), "a statement that acts keeps the order");
        (g.acts, g.recheck) = (false, true);
        assert!(lowering(&g, || order_free(Class::AvgF64, &PLAIN) && rechecked() && !crate::effects::deny_all(rechecked)), "licensed: raises re-run");
        assert!(!rechecked() && !plan_order(), "lowering restores");
        assert!(scan_raises(Class::SumMoney) && scan_raises(Class::AvgInterval) && !scan_raises(Class::SumF64) && !scan_raises(Class::SumI64), "no guard of their own");
        for c in [Class::User, Class::Collect(Collect::Array), Class::Collect(Collect::RangeIntersect)] {
            assert!(!order_free(c, &PLAIN), "{c:?}");
        }
        assert!(!order_free(Class::CountAny, &Mods { distinct: 1, ..PLAIN }), "DISTINCT keeps the order");
        assert!(!order_free(Class::SumI64, &Mods { order: 1, ..PLAIN }), "an ORDER BY's ties read the input order");
        assert!(!order_free(Class::SumI64, &Mods { split: Split::Final, ..PLAIN }), "a split call is not decided here");
    }

    #[test]
    fn the_absorb_reading() {
        use crate::ops::shared::agg_class::Stat;
        let free = [Class::CountStar, Class::CountAny, Class::SumI64, Class::SumI128, Class::SumNum, Class::AvgI128, Class::AvgNum, Class::BoolAnd, Class::BoolOr, Class::BitI64(Bit::And), Class::Min(Ext::Int), Class::Max(Ext::U64), Class::Min(Ext::Tid)];
        let by_order = [Class::SumMoney, Class::SumInterval, Class::AvgInterval, Class::BitVar(Bit::Or)];
        let kept = [Class::SumF32, Class::SumF64, Class::AvgF64, Class::CountPair, Class::Min(Ext::F64), Class::Max(Ext::Num), Class::Min(Ext::Opaque), Class::Collect(Collect::Range), Class::Collect(Collect::Array), Class::User];
        for c in free.into_iter().chain(by_order) {
            assert!(absorb_free(c, || false), "{c:?}");
        }
        for c in kept {
            assert!(!absorb_free(c, || true), "{c:?}");
        }
        assert!(absorb_free(Class::Max(Ext::Text), || true) && !absorb_free(Class::Max(Ext::Text), || false), "text extrema: by the collation");
        assert!(!absorb_free(Class::Stat3I128(Stat::VarSamp), || true) && !absorb_free(Class::Stat3Num(Stat::VarPop), || true));
        for c in by_order {
            assert!(!crate::effects::deny_all(|| absorb_free(c, || true)), "{c:?}: the plan-order run keeps the order");
        }
        assert!(crate::effects::deny_all(|| absorb_free(Class::SumI64, || true)), "an exact fold stays free there");
    }

    /// The family's membership decides, not an oid range: text_pattern_ops' `~<~` (2314) is a builtin operator of a
    /// non-default family.
    #[test]
    fn a_clause_orders_by_its_default_family() {
        let f = crate::catalog::NoFacts;
        assert!(default_order(&f, 97) && default_order(&f, 521));
        assert!(!default_order(&f, 2314) && !default_order(&f, 0) && !default_order(&f, 70_000));
    }
}
