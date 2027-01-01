//! A sorted group absorbs its key Sort: a Unique, a Group or a sorted aggregate directly over a full Sort whose keys
//! are exactly the group's keys (the same columns in the same order, each in the group's collation, through a built-in
//! ordering operator). Its records live in a keyed table and its emit sorts them by the keys, each in the direction
//! and NULL placement the group declares, so the Sort would only re-order rows the table then hashes: the node maps
//! the Sort's input and declares the Sort's directions on its keys itself.
//!
//! The Sort stays a pipe wherever its order could show:
//! - a key the emit would not order as the Sort did, or whose equal values can differ (anything but the word types
//!   catalog/word_order.rs `ordered` names and text under a deterministic collation), since the group's printed key is then
//!   its first row's;
//! - an aggregate outside `absorb_free`, an ORDER BY or direct argument inside a call, or a split aggregate;
//! - a DISTINCT call, unless `distinct_key_sort` absorbs the presort PostgreSQL put under it;
//! - DISTINCT ON (the first-of-run op reads the order);
//! - a Sort with a qual, an InitPlan, a hint or a Limit of its own;
//! - a Sort PostgreSQL keeps at a rescan (`rescan_kept`): its rewound rows are the keep boundary a rerun set reads, so the
//!   join below it runs once, where the absorbed group would refill at every re-open.
//!
//! A sorted aggregate over no key whose calls are all DISTINCT and order-free absorbs the presort PostgreSQL puts
//! under them (`distinct_sort`): the grouped distinct form hashes each call's set itself.
use gravity_program::ArenaVec;
use types_nodes::plannodes::{Agg, Plan};
use types_nodes::primnodes::{Aggref, OUTER_VAR};
use types_nodes::Node;

use crate::catalog::word_order;
use crate::facts::order::{call_order_free, distinct_order_free};
use crate::ops::shared::agg_class::Class;
use crate::ops::shared::agg::KeyDecl;
use crate::facts::hints::Hint;
use crate::catalog::typefacts;
use crate::walk::Builder;

pub use crate::facts::order::absorb_order_free as order_free;

/// The Sort a group absorbs: its node id, and per key column the Sort's direction and NULL placement.
pub struct KeySort {
    pub id: i32,
    dirs: ArenaVec<(i16, bool, bool)>,
    /// The Unique between the group and this Sort, which absorbs the Sort and hands its rows on unordered
    /// (`chain_of`); None when the Sort is the group's own child.
    pub chain: Option<i32>,
}

impl KeySort {
    /// Each key over one of the Sort's columns takes that column's direction and NULL placement, as `agg::ordered`
    /// reads them when the Sort is a pipe.
    pub fn direct(&self, keys: &mut [KeyDecl<'_>]) {
        for key in keys.iter_mut() {
            if let Some(&(_, desc, nulls_first)) = self.dirs.iter().find(|d| d.0 == key.resno) {
                (key.desc, key.nulls_first) = (desc, nulls_first);
            }
        }
    }
}

/// The key Sort under group node `plan` over key columns `cols` in collations `colls`, when the group may absorb it:
/// by the rule above, else under road `group.hashchain` where no reader reads the order it would keep (`road_sort`).
pub fn key_sort<'p>(b: &Builder<'p, '_>, plan: &'p Plan<'p>, cols: &[i16], colls: &[u32]) -> Option<KeySort> {
    sort_dirs(b, plan, cols, colls, true).or_else(|| road_sort(b, plan, cols, colls))
}

/// The same full Sort by any key type, or an Incremental Sort, which stays a pipe: a sorted group by more than eight
/// keys reads its directions past the eight keys an `Order` holds. The Sort's keys may go on past the group's.
pub fn wide_sort<'p>(b: &Builder<'p, '_>, plan: &'p Plan<'p>, cols: &[i16], colls: &[u32]) -> Option<KeySort> {
    sort_dirs(b, plan, cols, colls, false)
}

fn sort_dirs<'p>(b: &Builder<'p, '_>, plan: &'p Plan<'p>, cols: &[i16], colls: &[u32], absorbs: bool) -> Option<KeySort> {
    dirs_of(b, plan, cols, colls, absorbs, absorbs, !absorbs)
}

/// The full Sort under a sorted aggregate `a` by its keys `cols` (in collations `colls`) and then its DISTINCT calls'
/// argument, which PostgreSQL adds so that equal arguments meet: absorbed where every call folds to one result in any
/// row order (`distinct_free`) and the DISTINCT ones share one pair set (one argument, by its type's own equality, in
/// a class the set folds; or `tagged`), for the grouped distinct form hashes each group's set and `agg::map_agg`
/// orders the groups after it. A call left host-sorted would fold after its group's per-row work, which a keyed group
/// refuses where both may raise (lowerv4 regroup.rs). An Incremental Sort stays: its groups come one by one.
pub fn distinct_key_sort<'p>(b: &Builder<'p, '_>, a: &'p Agg<'p>, cols: &[i16], colls: &[u32]) -> Option<KeySort> {
    use crate::ops::shared::agg::AGG_SORTED;
    if a.aggstrategy != AGG_SORTED || cols.is_empty() || a.aggsplit != 0 || !distinct_free(b, a) {
        return None;
    }
    let (mut own, mut one, mut tags, mut n, mut first) = (true, true, true, cols.len(), None::<(Node<'p>, u32)>);
    let mut judge = |r: &Aggref<'p>| {
        let class = crate::ops::agg::trans::table::row(r.aggfnoid).map(|row| row.class);
        let folds = class.is_some_and(Class::pair_fold);
        if r.aggdistinct.is_nil() {
            tags &= folds || class == Some(Class::CountStar);
            return;
        }
        let arg = r.args.nth(0);
        let (x, coll) = *first.get_or_insert((arg, r.inputcollid));
        n += 1;
        own &= r.args.len() == 1 && folds;
        one &= coll == r.inputcollid && types_nodes::equal(x, arg);
        tags &= class == Some(Class::CountAny) && tagged(b, a.plan.lefttree, arg.as_target_entry().map_or(arg, |t| t.expr), r.inputcollid);
        own &= r.aggdistinct.iter().all(|n| n.as_sort_group_clause().and_then(|c| b.facts.key(crate::catalog::KeyReq::sort(c.sortop))).is_some_and(|o| o.default_family));
    };
    let seen = [&a.plan.targetlist, &a.plan.qual].iter().all(|l| l.iter().all(|n| aggrefs_in(n, &mut judge)));
    let sort = (seen && own && (one || (tags && n <= TAGGED_MAX))).then(|| dirs_of(b, &a.plan, cols, colls, true, true, true)).flatten()?;
    fires::fire("group.distinct_presort"); // shapecheck fire signal: a DISTINCT group's presort absorbed
    Some(sort)
}

/// The most group keys and DISTINCT calls `tagged` calls absorb a presort at: half of what the pair's flags word
/// holds, which also has the keys a target list adds.
const TAGGED_MAX: usize = 32;

/// Whether `count(DISTINCT e)` over the rows of `input` in collation `coll` is one the tagged pair set of several
/// arguments takes (agg `multi_grouped`), told before the group's input is mapped: an integer word or a text equal by
/// its bytes, whatever a relabel on the way to it says.
fn tagged<'p>(b: &Builder<'p, '_>, input: Option<Node<'p>>, e: Node<'p>, coll: u32) -> bool {
    crate::walk::stack_check(); // D3748
    let kind = |e: Node<'p>| crate::catalog::expr_type::type_of(e).and_then(crate::ops::agg::counted_text);
    let base = crate::facts::pinned::relabels(e);
    let Some(text) = kind(e).filter(|&t| kind(base) == Some(t) && (!t || (coll != 0 && b.facts.coll(coll).bytes_eq))) else { return false };
    let below = input.and_then(|n| n.as_plan()).zip(base.as_var().filter(|v| v.varno == OUTER_VAR && v.varlevelsup == 0 && v.varattno > 0));
    let Some((p, v)) = below else { return true };
    let entry = p.targetlist.iter().nth(v.varattno as usize - 1).and_then(|n| n.as_target_entry());
    entry.is_some_and(|t| kind(t.expr) == Some(text) && tagged(b, p.lefttree, t.expr, coll))
}

/// `same` asks every key to be one value when equal (`same_when_equal`), `longer` lets the Sort's keys go on past the
/// group's.
fn dirs_of<'p>(b: &Builder<'p, '_>, plan: &'p Plan<'p>, cols: &[i16], colls: &[u32], absorbs: bool, same: bool, longer: bool) -> Option<KeySort> {
    let s = plain_sort(b, plan, !absorbs).filter(|s| !absorbs || !rescan_kept(b, s))?;
    let sp = &s.plan;
    let n = cols.len();
    // keys past the group's (a presorted DISTINCT or ordered aggregate's argument) leave the directions as they are
    let extra = longer && s.numCols.max(0) as usize > n;
    if n == 0 || (s.numCols.max(0) as usize != n && !extra) || s.sortColIdx.len() < n || s.sortOperators.len() < n || s.nullsFirst.len() < n {
        return None;
    }
    let mut dirs = ArenaVec::with_capacity_in(n, b.arena);
    for i in 0..n {
        let (c, coll) = (cols[i], colls.get(i).copied().unwrap_or(0));
        if s.sortColIdx[i] != c || s.collations.get(i).copied().unwrap_or(0) != coll || c < 1 || c as usize > sp.targetlist.len() {
            return None;
        }
        let desc = b.facts.key(crate::catalog::KeyReq::sort(s.sortOperators[i])).and_then(crate::catalog::KeyOrder::dir)?;
        let v = sp.targetlist.nth(c as usize - 1).as_target_entry()?.expr.as_var()?;
        if same && !same_when_equal(b, v.vartype, v.vartypmod, coll) {
            return None;
        }
        dirs.push((c, desc, s.nullsFirst[i]));
    }
    Some(KeySort { id: sp.plan_node_id, dirs, chain: None })
}

/// The road, off by default, under which a sorted chain is served hashed where no reader reads the order it would pay
/// for.
pub const HASH_CHAIN_ROAD: &str = "group.hashchain";

/// The Sort under group node `plan` that `key_sort`'s rule keeps a pipe, absorbed where nothing reads the order it
/// would give. Each key in a deterministic collation; any other key type its hashed table keys (numeric by its image:
/// 1.0 = 1.00, as PostgreSQL's hash opclass). Which of two equal rows the group keeps is then the first to reach its
/// table, where PostgreSQL's Sort leaves equal keys in no fixed order either.
/// - `plan` is the Unique a sorted group above reads (`Builder::chain`): it hashes its rows with its full Sort absorbed and
///   hands them on unordered (`agg::map_set`).
/// - `plan`'s own rows may come in any order (`Builder::order_free`): its direct full Sort is absorbed and the emit hands the
///   groups on unordered (`agg::key_order`), so no key needs to order by its words. Fires `group.freesort`.
/// - Otherwise (no direct Sort, or the group's order read) `chain_of`.
fn road_sort<'p>(b: &Builder<'p, '_>, plan: &'p Plan<'p>, cols: &[i16], colls: &[u32]) -> Option<KeySort> {
    if cols.is_empty() || !b.facts.road_on(HASH_CHAIN_ROAD) {
        return None;
    }
    let det = |colls: &[u32], n: usize| (0..n).all(|i| colls.get(i).is_none_or(|&c| c == 0 || b.facts.coll(c).bytes_eq));
    if b.chain == Some(plan.plan_node_id) {
        return det(colls, cols.len()).then(|| dirs_of(b, plan, cols, colls, true, false, false)).flatten();
    }
    if let Some(s) = det(colls, cols.len()).then(|| dirs_of(b, plan, cols, colls, true, false, false)).flatten().filter(|_| b.order_free) {
        fires::fire("group.freesort"); // shapecheck fire signal (D4676): an order-free group's key Sort absorbed, any key type
        return Some(s);
    }
    chain_of(b, plan, cols, colls)
}

/// PostgreSQL's Sort -> Unique -> sorted group chain (a UNION's dedupe under a GROUP BY over its leading columns)
/// served hashed: group node `plan` directly over a Unique with no qual or InitPlan, keyed on each of its output
/// columns, over a full Sort that only re-orders (`plain_sort`, not kept at a rescan) by exactly the Unique's keys in
/// their collations, each deterministic; the group's keys are the Unique's leading keys in the same collations.
/// map_agg asks only for a sorted aggregate whose calls fold the same in any row order, nothing acting per group, no
/// hint; map_set for a Group.
///
/// The answer carries the Sort's directions and the Unique's node id (`KeySort::chain`): the Unique then absorbs its
/// Sort whatever the key types, and the group orders only its own groups by these keys where a reader above reads that
/// order; then the group's keys must order by their key words as the Sort did (`same_when_equal`). Fires
/// `group.hashchain`.
fn chain_of<'p>(b: &Builder<'p, '_>, plan: &'p Plan<'p>, cols: &[i16], colls: &[u32]) -> Option<KeySort> {
    let u = plan.lefttree?.as_unique()?;
    let up = &u.plan;
    if plan.righttree.is_some() || up.righttree.is_some() || !up.qual.is_nil() || !up.initPlan.is_nil() {
        return None;
    }
    let n = (u.numCols.max(0) as usize).min(u.uniqColIdx.len());
    let (ucols, ucolls) = (&u.uniqColIdx[..n], u.uniqCollations);
    if n < cols.len() || up.targetlist.len() != n || ucolls.len() < n {
        return None;
    }
    // every output column a key, each its input's column passed through (a planner Unique's dummy target list)
    for (i, e) in up.targetlist.iter().enumerate() {
        let v = e.as_target_entry()?.expr.as_var()?;
        if v.varno != OUTER_VAR || v.varlevelsup != 0 || v.varattno as usize != i + 1 || !ucols.contains(&((i + 1) as i16)) {
            return None;
        }
    }
    if (0..cols.len()).any(|i| cols[i] != ucols[i] || colls.get(i).copied().unwrap_or(0) != ucolls[i]) {
        return None;
    }
    if !ucolls[..n].iter().all(|&c| c == 0 || b.facts.coll(c).bytes_eq) {
        return None;
    }
    let mut ks = dirs_of(b, up, ucols, &ucolls[..n], true, false, false)?;
    if !b.order_free {
        let sp = &up.lefttree?.as_plan()?.targetlist;
        for (i, &c) in cols.iter().enumerate() {
            let v = sp.nth(c as usize - 1).as_target_entry()?.expr.as_var()?;
            if !same_when_equal(b, v.vartype, v.vartypmod, colls.get(i).copied().unwrap_or(0)) {
                return None;
            }
        }
    }
    ks.chain = Some(up.plan_node_id);
    fires::fire("group.hashchain"); // shapecheck fire signal (D4676): a sorted group over a Unique over its Sort, hashed
    Some(ks)
}

/// The full Sort directly under `plan` that only re-orders: no qual, InitPlan, hint or Limit of its own, and a target
/// list passing its input's columns through in order. With `incremental`, an Incremental Sort's sort too: only a pipe
/// reads it, the group never absorbs one.
fn plain_sort<'p>(b: &Builder<'p, '_>, plan: &'p Plan<'p>, incremental: bool) -> Option<&'p types_nodes::plannodes::Sort<'p>> {
    let l = plan.lefttree?;
    let s = l.as_sort().or_else(|| l.as_incremental_sort().filter(|_| incremental).map(|i| &i.sort))?;
    let sp = &s.plan;
    if plan.righttree.is_some() || sp.righttree.is_some() || sp.lefttree.is_none() || !sp.qual.is_nil() || !sp.initPlan.is_nil() {
        return None;
    }
    if Hint::of_sort(s).is_some() || b.limit.is_some_and(|l| l.0 == sp.plan_node_id) {
        return None;
    }
    let below = &sp.lefttree?.as_plan()?.targetlist;
    for (i, e) in sp.targetlist.iter().enumerate() {
        let x = e.as_target_entry()?.expr;
        // setrefs.c set_dummy_tlist_references keeps a Const as the Const (`SELECT DISTINCT (1) AS extra, ...`), the
        // same entry its input computes at that position, so it passes that column through too
        if x.as_const().is_some() {
            match below.iter().nth(i).and_then(|c| c.as_target_entry()) {
                Some(c) if types_nodes::equal(c.expr, x) => continue,
                _ => return None,
            }
        }
        let v = x.as_var()?;
        if v.varno != OUTER_VAR || v.varlevelsup != 0 || v.varattno as usize != i + 1 {
            return None;
        }
    }
    Some(s)
}

/// Whether PostgreSQL initializes Sort `s` with REWIND, MARK or BACKWARD: it then keeps its sorted rows at a rescan
/// that changes no param and rewinds them, never re-running its input. Unknown flags (the node not found) count as
/// kept.
fn rescan_kept(b: &Builder<'_, '_>, s: &types_nodes::plannodes::Sort<'_>) -> bool {
    use crate::lifetime::{BACKWARD, MARK, REWIND};
    crate::lifetime::eflags_in(b.stmt, s.plan.plan_node_id).is_none_or(|ef| ef & (REWIND | MARK | BACKWARD) != 0)
}

/// The Sort PostgreSQL puts under the DISTINCT calls of a plain aggregate, or of a sorted one whose every key the
/// planner dropped (numCols 0): the node's id when one call is DISTINCT and every call folds to one result in any row
/// order, so the distinct form's hashed sets need no order and the pinned keys read the scan. The Sort stays a pipe
/// beside:
/// - any order-sensitive call, and one that may raise by its partial sums over a join (`effects::raises_by_order`);
/// - for a plain Agg (map_agg's `keeps` asks it of a sorted one), a VOLATILE argument, FILTER or target list or one that
///   acts per group, which PostgreSQL runs in the Sort's order;
/// - DISTINCT calls over different arguments or collations: the Sort presorts one of them, the others sort their own input;
/// - an input of more than one relation that is not hash joins over relations (`hash_joined`): over a nested loop the hashed
///   set measured 1.4-1.6x slower than the Sort at 6 k-57 k rows, and a merge join is unmeasured;
/// - a RIGHT SEMI / RIGHT ANTI drain: it feeds the set alone, spooled, and its probe then runs on one worker (1.8-3.1x
///   slower than the Sort at 8 workers);
/// - over a draining join (`drains`), a numeric sum / avg / min / max rider (`numeric_rider`): the pair set does not hold it
///   over the drained side, so the plain end would sort the DISTINCT values on the leader (1.18x the Sort's form at 300k
///   rows, 8 workers);
/// - a draining join PostgreSQL estimates at fewer rows than `drain_set_rows`.
pub fn distinct_sort<'p>(b: &Builder<'p, '_>, a: &'p Agg<'p>) -> Option<i32> {
    use crate::ops::shared::agg::{AGG_PLAIN, AGG_SORTED};
    if !matches!(a.aggstrategy, AGG_SORTED | AGG_PLAIN) || a.numCols > 0 || a.aggsplit != 0 {
        return None;
    }
    if a.aggstrategy == AGG_PLAIN {
        let (cx, lists) = (crate::effects::Cx::new(b.stmt, b.facts, b.arena), [&a.plan.targetlist, &a.plan.qual]);
        if crate::effects::agg::volatile_inputs(&cx, &lists) || crate::effects::agg::per_group_acts(&cx, &lists) {
            return None;
        }
    }
    // a pinned column prints from the group's first input row, the Sort's first. One whose equal values are not one
    // image (a numeric's dscale, a float's -0 / 0, a bpchar, a nondeterministic collation) is the plain fold's kept
    // column, so the Sort stays a pipe: lowerv4 feeds the group in its exact order and keeps PostgreSQL's first row
    if a.aggstrategy == AGG_SORTED && pin_shows_member(b, a) {
        return None;
    }
    let s = plain_sort(b, &a.plan, false).filter(|s| !rescan_kept(b, s))?;
    let (mut calls, mut any, mut one, mut raises, mut numeric, mut word) = (true, false, true, false, false, true);
    let mut first: Option<(ArenaVec<Node<'p>>, u32)> = None;
    let mut judge = |r: &Aggref<'p>| {
        calls &= distinct_order_free(b, r) || call_order_free(b, r);
        let class = crate::ops::agg::trans::table::row(r.aggfnoid).map(|row| row.class);
        raises |= class.is_some_and(crate::effects::raises_by_order);
        numeric |= r.aggdistinct.is_nil() && class.is_some_and(numeric_rider);
        if r.aggdistinct.is_nil() {
            return;
        }
        any = true;
        word &= r.aggargtypes.iter().all(|t| one_word(b, t));
        if let Some((args, coll)) = &first {
            one &= *coll == r.inputcollid && args.len() == r.args.len() && args.iter().zip(r.args.iter()).all(|(x, y)| types_nodes::equal(*x, y));
            return;
        }
        let mut args = ArenaVec::new_in(b.arena); // alloc: Cold
        args.extend(r.args.iter());
        first = Some((args, r.inputcollid));
    };
    let seen = [&a.plan.targetlist, &a.plan.qual].iter().all(|l| l.iter().all(|n| aggrefs_in(n, &mut judge)));
    let drained = s.plan.lefttree.is_some_and(drains) && (numeric || crate::admit::plan_rows(&s.plan) < drain_set_rows(b, word));
    let joined = a.aggstrategy == AGG_PLAIN && !s.plan.lefttree.is_some_and(one_relation) && (raises || !s.plan.lefttree.is_some_and(hash_joined) || drained);
    (seen && calls && any && !joined && (one || a.aggstrategy == AGG_SORTED)).then_some(s.plan.plan_node_id)
}

/// Whether Agg `a` reads, outside its aggregates (its non-junk target list and its qual), an input column whose equal
/// values are not one image under its type and collation.
fn pin_shows_member(b: &Builder<'_, '_>, a: &Agg<'_>) -> bool {
    use crate::facts::demand::{agg_reads, Junk};
    let mut many = false;
    agg_reads(&a.plan.targetlist, &a.plan.qual, Junk::Skip, &mut |v| many |= !crate::catalog::keysem::one_image(b.facts, v.vartype, v.varcollid));
    many
}

/// A scan, or a Gather over one.
fn one_relation(n: Node<'_>) -> bool {
    let scan = |n: Node<'_>| n.as_seq_scan().is_some() || n.as_index_scan().is_some() || n.as_index_only_scan().is_some() || n.as_bitmap_heap_scan().is_some();
    scan(n) || n.as_gather().is_some_and(|g| g.plan.lefttree.is_some_and(scan))
}

/// Whether the plan under `n` is hash joins over relations only: a scan (`one_relation`), a Gather over one, or a hash
/// join whose two sides are such plans and that does not drain its build (inner, left, semi, anti) or drains it into
/// the joined rows (`drain_hands`).
fn hash_joined(n: Node<'_>) -> bool {
    crate::walk::stack_check();
    if one_relation(n) {
        return true;
    }
    if let Some(h) = n.as_hash() {
        return h.plan.lefttree.is_some_and(hash_joined);
    }
    n.as_hash_join().is_some_and(|j| (!crate::join::hash_drains(j.join.jointype) || drain_hands(j.join.jointype)) && j.join.plan.lefttree.is_some_and(hash_joined) && j.join.plan.righttree.is_some_and(hash_joined))
}

/// A draining hash join whose probe hands its joined rows on beside the drain (RIGHT, FULL), so that the probe's
/// parallel arms feed the absorbing set. A RIGHT SEMI / RIGHT ANTI probe hands nothing on (lowerv4 drain/lower.rs
/// `alone`).
fn drain_hands(jt: types_nodes::jointype::JoinType) -> bool {
    use types_nodes::jointype::JoinType;
    matches!(jt, JoinType::JOIN_RIGHT | JoinType::JOIN_FULL)
}

/// Whether the hash joins under `n`, as `hash_joined` admits them, hold a draining one (RIGHT, FULL).
fn drains(n: Node<'_>) -> bool {
    crate::walk::stack_check();
    if let Some(h) = n.as_hash() {
        return h.plan.lefttree.is_some_and(drains);
    }
    n.as_hash_join().is_some_and(|j| drain_hands(j.join.jointype) || j.join.plan.lefttree.is_some_and(drains) || j.join.plan.righttree.is_some_and(drains))
}

/// PostgreSQL's estimate of the joined rows under which a draining join keeps the Sort: the break-even of the Sort's
/// form and the absorbed set's (`cost::drain_set`), per DISTINCT key representation (`word`: every DISTINCT argument
/// one by-value word) at the server's width (`Facts::width`; none off a backend takes PostgreSQL's default). A stale
/// width or estimate only picks the slower of two forms with the same answers.
fn drain_set_rows(b: &Builder<'_, '_>, word: bool) -> f64 {
    use gravity_program::cost::drain_set;
    drain_set::set_rows(word, b.facts.width().unwrap_or(drain_set::DEFAULT_WIDTH))
}

/// A by-value word, which the set's key holds inline; a type the catalog does not know counts as wide.
fn one_word(b: &Builder<'_, '_>, typid: u32) -> bool {
    typefacts::facts_of(b.facts, typid).is_some_and(|t| t.byval && t.words == 1)
}

/// A call whose packed register reads its argument's column form (`num_scale`).
fn numeric_rider(c: Class) -> bool {
    use crate::ops::shared::agg_class::Ext;
    matches!(c, Class::SumNum | Class::AvgNum | Class::Min(Ext::Num) | Class::Max(Ext::Num))
}

/// The stop road over a DISTINCT group's presort (facts/stream.rs `presort_stop`): one DISTINCT call or more
/// (`distinct_order_free`), every other call order-free (`call_order_free`), and every call seen.
pub fn distinct_free<'p>(b: &Builder<'p, '_>, a: &'p Agg<'p>) -> bool {
    let (mut calls, mut any) = (true, false);
    let mut judge = |r: &Aggref<'p>| {
        let d = !r.aggdistinct.is_nil();
        calls &= if d { distinct_order_free(b, r) } else { call_order_free(b, r) };
        any |= d;
    };
    let seen = [&a.plan.targetlist, &a.plan.qual].iter().all(|l| l.iter().all(|n| aggrefs_in(n, &mut judge)));
    seen && calls && any
}

/// Each aggregate call in `n` to `f` (not into its arguments: a DISTINCT's clauses are no expression); false when a
/// node the walk cannot see into could hide one.
fn aggrefs_in<'p>(n: Node<'p>, f: &mut dyn FnMut(&Aggref<'p>)) -> bool {
    crate::walk::stack_check(); // D3748
    if let Some(r) = n.as_aggref() {
        f(r);
        return true;
    }
    let mut ok = true;
    crate::expr::kids(n, &mut |k| ok &= aggrefs_in(k, f)) && ok
}

/// A key the emit orders as the Sort did, whose equal values are one value: a word type catalog/word_order.rs
/// `ordered` names (a domain by its base), or a text-like one under a deterministic collation (a char(n) padded to n,
/// so its trimmed equals are its byte equals).
pub(crate) fn same_when_equal(b: &Builder<'_, '_>, typid: u32, typmod: i32, coll: u32) -> bool {
    let Some(tf) = typefacts::facts_of(b.facts, typid) else { return false };
    let coll_ok = coll == 0 || b.facts.coll(coll).bytes_eq;
    if tf.image.is_word() {
        return coll_ok && word_order::ordered(&tf);
    }
    tf.image.text_trim().is_some_and(|bpchar_trim| coll_ok && (!bpchar_trim || typmod > 0))
}
