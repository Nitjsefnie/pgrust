//! Host-sorted DISTINCT aggregates, and the pair groups re-declared for them before lowering.
//!
//! A DISTINCT aggregate the pair set cannot hold folds host-sorted (`sorted`), as PostgreSQL's
//! process_ordered_aggregate_single does: the group keeps its inputs past the FILTER and the strict check, and its
//! final sorts them by the DISTINCT clause's operator and collation, drops the equal ones and folds the rest in that
//! order, so float, numeric, text and collations match PostgreSQL exactly. A pair-form group (`GroupForm::Distinct`:
//! the first DISTINCT argument its last key) the pair set cannot serve (`unpaired`) is re-declared (`regroup`) as
//! decompose declares a group with no pair set: the argument key dropped, every DISTINCT aggregate host-sorted, the
//! group sorted, since PostgreSQL never hashes a group with a DISTINCT aggregate, or plain with no group key. The
//! re-declared groups are an overlay (`Overlay`) that `Gx::group_of` consults first; the graph stays decompose's. What
//! cannot be re-declared (`blocked`) keeps the pair form, whose makers hand it to keyed.distinct_multi, which names
//! why.
use gravity_abi::breaker::{KeyKind, SlotKind};
use gravity_decompose::ops::shared::agg::fold_of;
use gravity_decompose::ops::shared::agg::{AggDecl, FinalForm, GroupDecl, GroupForm, NONE};
use gravity_decompose::ops::shared::agg_class::{Class, Trans};
use gravity_decompose::catalog::Facts;
use gravity_decompose::effects::{unobservable, Effects, Licence};
use gravity_decompose::facts::order::presorted_call;
use gravity_expr::Catalog;
use gravity_decompose::graph::Layout;
use gravity_decompose::{Op, PipelineGraph, Source};
use gravity_program::protos::{Proto, ProtoKind};
use gravity_program::{ArenaRef, ArenaVec};
use types_nodes::Node;

use crate::effects::visible::group::{builtin, fin_acts, trans_acts};
use crate::frame::px::Px;
use crate::ops::shared::agg::{sort_cols, sorted};
use mcx::CollectIn;
use mcx::{Mcx, PgVec};

fn pair(d: &AggDecl<'_>) -> bool {
    matches!(d.final_, FinalForm::PairCount | FinalForm::PairFold)
}

fn host_sorted<'p>(d: &AggDecl<'p>) -> AggDecl<'p> {
    if d.mods.distinct == 0 {
        return *d;
    }
    let reg = fold_of(d.class, d.fnoid, false, false).0;
    AggDecl { reg, slot: NONE, count_slot: NONE, final_: FinalForm::Distinct, trans: Trans::Var, ..*d }
}

/// Whether the pair set cannot hold pair-form group `g`, as the `pair_filter`s of keyed/pairs.rs,
/// keyed/distinct_plain.rs and keyed/hashagg_rec.rs refuse it.
fn unpaired(g: &GroupDecl<'_>) -> bool {
    if crate::ops::shared::agg::tagged_multi(g) {
        return crate::ops::group::pairs_multi::blocked(g);
    }
    let Some(arg) = g.keys.last().filter(|k| k.resno == 0 && g.form == GroupForm::Distinct) else { return false };
    let int = matches!(arg.kind, KeyKind::I32 | KeyKind::I64);
    let folded = |d: &&AggDecl<'_>| int && matches!(fold_of(d.class, d.fnoid, false, false).1.abi(), Some(SlotKind::SumI64 | SlotKind::SumI128 | SlotKind::AvgI128 | SlotKind::MinI64 | SlotKind::MaxI64));
    let folds = || g.aggs.iter().filter(|d| d.final_ == FinalForm::PairFold);
    let filtered = g.aggs.iter().any(|d| pair(d) && d.filter.is_some()) && g.aggs.iter().filter(|d| pair(d)).count() > 1;
    g.aggs.iter().any(|d| !pair(d) && d.slot == NONE) || folds().count() > 3 || !folds().all(|d| folded(&d)) || filtered || past_owner_words(g)
}

/// Whether pair-form group `g`'s pair record may run past 255 words: the distinct owner names the pair's flags word by
/// a byte and the group-flags form builds its accumulator keys in a 255-word buffer (`ACC_KEYS_MAX`). An upper bound
/// read before lowering: decompose's key words (the key image takes no more) and a flags word per 64 nullable keys.
fn past_owner_words(g: &GroupDecl<'_>) -> bool {
    g.layout.keys.len() + gravity_abi::breaker::flag_words(g.keys.len()) > u8::MAX as usize
}

/// Whether the riders of `g` (its aggregates but the DISTINCT and host-sorted ORDER BY ones) may take its rows in any
/// order: each is `order_free`, or sorts its own input (WITHIN GROUP); or the group is plain and PostgreSQL presorted
/// none of its aggregates, so it too feeds the riders its input order; or they meet their rows in PostgreSQL's order
/// (`fed_in_order`, `distinct_fed`).
pub fn riders_free(a: ArenaRef, graph: &PipelineGraph<'_>, g: &GroupDecl<'_>) -> bool {
    let own = |d: &&AggDecl<'_>| d.mods.distinct > 0 || sort_cols(d) || d.mods.order > 0 && crate::effects::visible::agg::order_free(d, true) || matches!(d.class, Class::OrderedSet(_) | Class::Hypothetical(_));
    let presorted = gravity_decompose::facts::order::presorted(g);
    g.form == GroupForm::Plain && !presorted || fed_in_order(graph, g) || distinct_fed(graph, g) || crate::graph::order_free(&copy(a, g, g.form, g.keys.len(), g.aggs.iter().filter(|d| !own(d)).copied()))
}

/// Whether sorted or plain group `g`'s riders fold in the order PostgreSQL's Agg feeds them beside its DISTINCT
/// aggregates, whatever their class. PostgreSQL sorts the Agg's input by the group keys, then the DISTINCT argument,
/// and folds every rider per row in that order. It holds when:
///
/// - `g` has no grouping set, two-pass or hint, and a plain one is not of the shape `presorted`'s per-row form takes;
/// - every DISTINCT aggregate folds host-sorted and is built in over built-in types: its transitions run at the final here
///   and per row beside the riders' in PostgreSQL, so they may call no user code whose NOTICE or write would move;
/// - `g` reads the drain of the Sort PostgreSQL put under its Agg through projections alone (`presorted::in_sort_order`; a
///   streamed group by the pipeline its `Op::GroupRun` runs in, up to that op).
///
/// The host-sorted states make the keyed record run its program at width 1, so each group's rows fold in that drain's
/// order. Rows tied on every Sort key come in an order PostgreSQL leaves free, a collect's included. Where a DISTINCT
/// transition at the final may act or raise out of PostgreSQL's order, `call_order` and `redeclare_stream` refuse by
/// name. Where float folds may go in any order the pair form serves these groups; this is for the plan-order lowering
/// (`effects::denying`), where a float8 average's partial sums otherwise overflow out of PostgreSQL's order.
pub fn distinct_fed(graph: &PipelineGraph<'_>, g: &GroupDecl<'_>) -> bool {
    let plain = g.form == GroupForm::Plain && !crate::ops::group::presorted::shaped(graph, g);
    let form = (g.form == GroupForm::Sorted || plain) && g.set.is_none() && g.two_pass.is_none() && g.hints.iter().all(Option::is_none);
    let quiet = |d: &AggDecl<'_>| sorted(d) && d.class != Class::User && builtin(d);
    let host = g.aggs.iter().any(|d| d.mods.distinct > 0) && g.aggs.iter().all(|d| d.mods.distinct == 0 || quiet(d));
    let fed = match graph.streams.iter().find(|s| s.node_id == g.node_id) {
        Some(s) => crate::ops::group::presorted::in_sort_order(graph, s),
        None => crate::ops::group::presorted::in_sort_order(graph, g),
    };
    form && host && fed
}

/// Whether group `g`'s riders fold in the order PostgreSQL's Agg feeds them, whatever their class: every host-sorted
/// aggregate is an ORDER BY one, whose hosted Sorted spec keeps the aggregate arena serial (one slot, width 1); the
/// group has no grouping set, two-pass or hint and reads the drain of the Sort PostgreSQL put under its Agg through
/// projections alone. Rows tied on every Sort key come in an order PostgreSQL leaves free, so a float sum's value and
/// its overflow are PostgreSQL's for some tie order.
pub fn fed_in_order(graph: &PipelineGraph<'_>, g: &GroupDecl<'_>) -> bool {
    let form = matches!(g.form, GroupForm::Plain | GroupForm::Sorted) && g.set.is_none() && g.two_pass.is_none() && g.hints.iter().all(Option::is_none);
    let ordered = g.aggs.iter().any(sort_cols) && g.aggs.iter().all(|d| d.mods.distinct == 0);
    form && ordered && crate::ops::group::presorted::in_sort_order(graph, g)
}

/// Why group `g` cannot fold its host-sorted aggregates at its final (`None`: it can) without NOTICEs, writes,
/// sequence values or the error leaving PostgreSQL's order. PostgreSQL runs every sorted transition before any final;
/// the ends fold each host-sorted aggregate at its own final (aggno order), and every one ahead of the finals where
/// that order could be seen (effects `folds_ahead`).
///
/// One that may raise or act refuses in a grouping set's keyed arm, whose emit does not follow PostgreSQL's group
/// order, and in a keyed end that does not stream (`Op::GroupRun` at `nops`) unless the per-row work is `still`:
/// PostgreSQL finalizes each group before it reads the next's rows. `still`: every argument, FILTER, other aggregate's
/// transition and op up to `nops` is raise-free (`quiet`) over rows made first (a scan's, a Sort's). Served there, the
/// emit finalizes a group as it hands it on, so FETCH n finalizes n groups, as in PostgreSQL.
///
/// A comparator of the user's (`user_sort`) is served in any group: which pairs a sort compares is the
/// implementation's choice in PostgreSQL too, so its raises, call count and NOTICEs are free; it does not count where
/// PostgreSQL presorted through the Sort under its Agg (effects `resorts_presorted`). A presorted ordered user-defined
/// aggregate, whose transfn PostgreSQL calls per row, must be the only one. None of this applies to a plain or
/// streamed group whose host-sorted aggregates all advance per row in PostgreSQL's order (effects
/// `ordered_fed_acting`).
pub fn call_order(px: &mut Px<'_, '_>, g: &GroupDecl<'_>, (k, nops): (usize, usize), quiet: &dyn Fn(Node<'_>) -> bool) -> Result<Option<Licence>, &'static str> {
    let gx = px.gx;
    if crate::effects::ordered_fed_acting(gx, g) {
        return Ok(None);
    }
    let hs: PgVec<'_, &AggDecl<'_>> = g.aggs.iter().filter(|d| sorted(d)).collect_in(px.mcx());
    let cmp = |d: &AggDecl<'_>| !crate::effects::resorts_presorted(gx, g, d);
    let (p, acts) = (&gx.pipelines()[k], hs.iter().any(|d| trans_acts(gx.facts, gx.catalog, d, cmp(d)) || fin_acts(gx, d)));
    if acts && g.set.is_some() {
        let l = (!crate::effects::visible::group::acts(gx, g)).then(|| px.ahead_unchecked(k, Effects::RAISES)).flatten();
        return l.map(Some).ok_or("D1371: a host-sorted aggregate that may raise or act in a grouping set (the emit runs its groups in another order than PG's)");
    }
    let keyed = acts && g.form != GroupForm::Plain && !matches!(p.ops.get(nops), Some(Op::GroupRun(_)));
    let user = g.aggs.iter().any(|d| sort_cols(d) && d.class == Class::User) && hs.iter().any(|d| presorted_call(d));
    let own = |d: &AggDecl<'_>| (sorted(d) || !trans_acts(gx.facts, gx.catalog, d, true)) && d.node.as_aggref().is_some_and(|r| r.args.iter().all(quiet) && r.aggfilter.is_none_or(quiet));
    let op = |op: &Op<'_>| match op { Op::Filter(n) | Op::Gate(n) => quiet(*n), Op::Project(l) => l.iter().all(quiet), _ => false };
    let made = |q: usize| gx.pipelines().get(q).is_some_and(|x| matches!(x.ops.last(), Some(Op::Sort(s)) if s.presorted == 0)) && gx.drained_group(q).is_none();
    // an index scan's rows too, its keys and recheck `quiet`: PostgreSQL makes nothing but the rows there either, and
    // its filters are this pipeline's ops, judged below
    let rows = match &p.source {
        Source::Breaker { slot } => gx.life_of(k, *slot).is_some_and(|l| made(l.0 as usize)),
        Source::Range { .. } | Source::Const => true,
        Source::Index { keys, recheck, .. } => keys.iter().all(|x| quiet(x.value)) && recheck.iter().all(quiet),
        _ => false,
    };
    let still = (keyed || user) && rows && p.ops[..nops].iter().all(op) && g.aggs.iter().all(own);
    // over rows made first, what is not `still` folds ahead under the licence; so over an index scan's rows and a Sort
    // PostgreSQL runs incrementally on a scan's rows, since it streams both in the same order
    let scan = matches!(p.source, Source::Index { .. });
    // over a full Sort of another group's rows: PostgreSQL's Sort reads that group's whole output before its first row
    // too, so only this pipeline's ops run as a batch
    let drained_sort = |q: usize| gx.drained_group(q).is_some() && gx.pipelines().get(q).is_some_and(|x| matches!(x.ops.last(), Some(Op::Sort(s)) if s.presorted == 0));
    let sorted_groups = match &p.source { Source::Breaker { slot } => gx.life_of(k, *slot).is_some_and(|l| drained_sort(l.0 as usize)), _ => false };
    let inc = crate::effects::incremental_feed(gx, k); // its ops, scan and Sort are the batch's feed
    let feeds: PgVec<'_, (usize, usize)> = core::iter::once((k, nops)).chain(inc.map(|q| (q, gx.pipelines()[q].ops.len()))).collect_in(px.mcx());
    let licence = ((keyed || user) && (rows || scan || sorted_groups || inc.is_some()) && !(still && (!user || hs.len() == 1))).then(|| crate::effects::fold_ahead(px, &g.aggs[..], &feeds)).flatten();
    let licensed = licence.is_some();
    if user && !(hs.len() == 1 && still) && !licensed { return Err("D1371: an ordered user-defined aggregate PG presorted beside other per-row work (PG calls its transfn per input row)") }
    // A plain group folds its host-sorted aggregates at its final beside riders that read no row order, where
    // PostgreSQL runs an `aggpresorted` one's transition per input row, in aggno order between the other aggregates'
    // FILTERs, arguments and transitions. Beside one that may raise or act every aggregate must be `own`, else a
    // FILTER reads what the transition changed (currval after its nextval) or raises before the transition's own
    // error. One PostgreSQL did not presort it folds at its final, as the host does. The host sort's comparator does
    // not count: PostgreSQL's presorted Agg never calls it per row.
    let per_row = |d: &AggDecl<'_>| presorted_call(d) && trans_acts(gx.facts, gx.catalog, d, false) && !crate::effects::visible::agg::still(gx, d);
    // A presorted user aggregate that folds ahead under the licence (`licensed`: nothing in the batch acts, a raise
    // re-runs the statement in plan order) needs no refusal. `own`'s class list alone flags transitions that cannot
    // raise (json_agg over int4, var_samp over numeric, mode() over a built-in type), so `still` is asked too.
    let calm = |d: &AggDecl<'_>| own(d) || crate::effects::visible::agg::still(gx, d) && d.node.as_aggref().is_some_and(|r| r.args.iter().all(quiet) && r.aggfilter.is_none_or(quiet));
    // where no aggregate acts, every evaluation PostgreSQL makes per row runs here too: the statement raises exactly
    // where PostgreSQL's does and only which error comes first moves, which is served
    if g.form == GroupForm::Plain && !licensed && hs.iter().copied().any(per_row) && riders_free(px.arena, gx.graph, g) && !g.aggs.iter().all(calm) && crate::effects::visible::group::acts(gx, g) {
        return Err("D2824: beside an aggregate PG presorted that may raise or act, an aggregate argument, FILTER or transition that may (PG runs its transition per input row between them)");
    }
    if keyed && (still || licensed) { px.declare_proto(Proto::new(ProtoKind::Volatile, k as u16)) } // D439: a pull runs no group ahead of its count
    if keyed && !still && !licensed {
        return Err("D1371: a host-sorted aggregate that may raise or act in a keyed group beside per-row work that may (PG finalizes each group before the next group's rows)");
    }
    // the licence of the per-row work a keyed group runs ahead of PostgreSQL's group-by-group finals: `fold_ahead`'s,
    // else `still`'s; a plain or streamed group runs none ahead
    let l = if licence.is_some() || !(keyed && still) { licence } else { unobservable(Effects::NONE) };
    // the run-ahead tracer reads it on the group's pipeline (`fold_ahead`'s is held on its feeds)
    if let Some(l) = &l {
        px.hold(k, l);
    }
    Ok(l)
}

/// Why group `g` cannot fold its DISTINCT aggregates host-sorted, `None` when it can. A rider reading the row order
/// passes where `presorted` admits the group; a pair-form one is judged as `host` re-declares it, so that
/// keyed.distinct_multi names why `redeclare` could not.
pub fn blocked(a: ArenaRef, graph: &PipelineGraph<'_>, facts: &dyn Facts, g: &GroupDecl<'_>) -> Option<&'static str> {
    if g.aggs.iter().any(|d| d.mods.distinct > 0 && !sorted(&host_sorted(d))) {
        return Some("a DISTINCT aggregate of a user-defined or ordered-set aggregate (PG's hosted sort)");
    }
    if let (false, Err(why)) = (riders_free(a, graph, g), presorted(graph, facts, host(a, g).as_ref().unwrap_or(g))) {
        return Some(why);
    }
    if g.two_pass.is_some() || g.hints.iter().any(Option::is_some) {
        return Some("a DISTINCT in a planned two-pass group");
    }
    None
}

/// The full Sort pipeline whose PostgreSQL order group `g`'s presorted form needs: sort/exact_feed.rs orders that
/// Sort's run by PostgreSQL's qsort in arrival order. Reads the group as `blocked` does.
pub fn exact_feed(a: ArenaRef, graph: &PipelineGraph<'_>, facts: &dyn Facts, g: &GroupDecl<'_>) -> Option<usize> {
    let h = host(a, g);
    // a pinned group's kept columns read its first row, which only its plain re-declaration keeps, so its riders are
    // judged there
    let riders = if g.empty_no_row && !crate::graph::grouped(g) { h.as_ref().unwrap_or(g) } else { g };
    if riders_free(a, graph, riders) {
        return None;
    }
    crate::ops::group::presorted::check(graph, facts, h.as_ref().unwrap_or(g)).ok().flatten()
}

fn copy<'p>(a: ArenaRef, g: &GroupDecl<'p>, form: GroupForm, n: usize, aggs: impl Iterator<Item = AggDecl<'p>>) -> GroupDecl<'p> {
    let words = g.keys.get(n).map_or(g.layout.keys.len(), |k| k.word as usize);
    let mut keys = ArenaVec::with_capacity_in(n, a);
    keys.extend(g.keys[..n].iter().copied());
    let mut v = ArenaVec::with_capacity_in(g.aggs.len(), a);
    v.extend(aggs);
    let mut pinned = ArenaVec::with_capacity_in(g.pinned.len(), a);
    pinned.extend(g.pinned.iter().copied());
    let layout = Layout::with_sentinel(a, g.layout.keys[..words].iter().copied(), g.layout.slots.iter().copied(), g.layout.nn, g.layout.sentinel);
    GroupDecl { slot: g.slot, producer: g.producer, node_id: g.node_id, form, hints: g.hints, layout, keys, aggs: v, two_pass: g.two_pass, groups: g.groups, top: g.top, set: g.set, empty_no_row: g.empty_no_row, pinned, finals: g.finals }
}

/// Pair-form group `g` with no pair set; `None` for any other group. A grouping set's arm stays one (each set sorts
/// its own DISTINCT inputs, as in nodeAgg) but the empty set's, a plain fold: decompose's `map_sets` gives that one no
/// `SetDecl` either.
fn host<'p>(a: ArenaRef, g: &GroupDecl<'p>) -> Option<GroupDecl<'p>> {
    let n = g.keys.len().checked_sub(1).filter(|&n| g.form == GroupForm::Distinct && g.keys[n].resno == 0)?;
    // a tagged form's arguments are every resno-0 key after the group keys
    let n = if crate::ops::shared::agg::tagged_multi(g) { g.keys.iter().position(|k| k.resno == 0).unwrap_or(n) } else { n };
    let mut d = copy(a, g, if n > 0 { GroupForm::Sorted } else { GroupForm::Plain }, n, g.aggs.iter().map(host_sorted));
    d.set = g.set.filter(|_| n > 0);
    Some(d)
}

/// Pair-form group `g` re-declared by `host` where the pair set cannot hold it, or where its riders read the row
/// order, which the pair ends do not keep; `None` otherwise or when `blocked`.
fn redeclare<'p>(a: ArenaRef, graph: &PipelineGraph<'p>, facts: &dyn Facts, g: &GroupDecl<'p>) -> Option<GroupDecl<'p>> {
    let reads = || !crate::graph::order_free(g);
    // a group whose every key the planner dropped (`empty_no_row`) folds plain: its pinned columns come from the
    // group's first row, which the pair ends do not keep
    let pinned = g.empty_no_row && !crate::graph::grouped(g);
    let d = (unpaired(g) || reads() || pinned).then(|| host(a, g)).flatten()?;
    blocked(a, graph, facts, &d).is_none().then_some(d)
}

/// Streamed pair-form group `g` re-declared as `redeclare` does. PostgreSQL runs a presorted DISTINCT aggregate's
/// transfn per new value as the row comes, between the VOLATILE arguments' calls; the host-sorted one runs at the
/// group's end, so each must be quiet (`trans_acts`). One PostgreSQL did not presort folds at the group's final there
/// too, before the next group's first row: it may act.
fn redeclare_stream<'p>(a: ArenaRef, graph: &PipelineGraph<'p>, facts: &dyn Facts, catalog: &dyn Catalog<'_>, g: &GroupDecl<'p>) -> Option<GroupDecl<'p>> {
    let d = redeclare(a, graph, facts, g)?;
    (d.form == GroupForm::Sorted && d.aggs.iter().all(|x| x.mods.distinct == 0 || !presorted_call(x) || !trans_acts(facts, catalog, x, true))).then_some(d)
}

/// The groups lowering reads in place of decompose's. A plain re-declaration keeps decompose's Distinct breaker in the
/// graph; the plain end lays it out as its one-record region.
pub struct Overlay<'g, 'p> {
    groups: PgVec<'g, GroupDecl<'p>>,
    /// By `Op::GroupRun` index.
    streams: PgVec<'g, Option<GroupDecl<'p>>>,
}

impl<'g, 'p> Overlay<'g, 'p> {
    /// The re-declared group whose records pipeline `life` produces.
    pub fn group(&self, life: gravity_program::LifeId) -> Option<&GroupDecl<'p>> {
        self.groups.iter().find(|g| g.producer == life)
    }

    pub fn stream(&self, i: usize) -> Option<&GroupDecl<'p>> {
        self.streams.get(i)?.as_ref()
    }
}

pub fn regroup<'g, 'p>(a: ArenaRef, mcx: Mcx<'g>, graph: &PipelineGraph<'p>, facts: &dyn Facts, catalog: &dyn Catalog<'_>) -> Option<Overlay<'g, 'p>> {
    let groups: PgVec<'g, GroupDecl<'p>> = graph.groups.iter().filter_map(|g| redeclare(a, graph, facts, g)).collect_in(mcx);
    let mut streams: PgVec<'g, Option<GroupDecl<'p>>> = graph.streams.iter().map(|g| redeclare_stream(a, graph, facts, catalog, g)).collect_in(mcx);
    // a streamed group an embedded inner runs names that inner; decompose names graph pipelines only
    for (i, k) in crate::pipes::Pipes::of(&graph.pipelines).stream_producers(&graph.streams, mcx) {
        let g = streams[i].as_ref().unwrap_or(&graph.streams[i]);
        let mut c = copy(a, g, g.form, g.keys.len(), g.aggs.iter().copied());
        c.producer = gravity_program::LifeId(k as u16);
        streams[i] = Some(c);
    }
    (!groups.is_empty() || streams.iter().any(Option::is_some)).then_some(Overlay { groups, streams })
}

pub use crate::ops::group::presorted::presorted;
