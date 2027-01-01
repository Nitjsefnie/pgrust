//! Kind `nest.cte`: a CteScan over a shared lazy store, in pull form.
//! As in PostgreSQL (nodeCtescan.c) the first CteScan to read past the stored rows pulls the CTE's plan, and every
//! reader has its own read pointer.
//! The store: one per CTE, never reset while the statement runs: nest.spool's record (nest/spool_rec.rs `Rec`) and
//! three more words zeroed at bind: the pull's budget, the rows it took, the end flag. The CTE object
//! (`ProtoKind::Cte`, exec v4/m8_cte.rs, `arg` = the first of the three words) is the handle `m8_cte_pull` takes.
//! The end (the CTE's Materialize): each row is appended and counted; once the pull's budget is taken the pipeline
//! stops resumably after the row, so no row is lost or produced twice.
//! The reader: its position is its own open word, reset at every (re)open. Past the stored rows it calls
//! `m8_cte_pull(ctx, h, budget)` (0: stopped, 1: the CTE ended, 2: an error held behind the rows the pull stored,
//! below 0: its error), which runs the CTE's pulled set on through the leader's frame, so a CTE no reader reaches
//! never runs. The budgets are `Pull`'s. No pull goes past the reader's frame::iface bound (a Limit's count + offset),
//! unless the CteScan's own qual drops rows the bound never counts (`make_source`). Every reader runs on the leader,
//! as its pull does, but an order-free reader of a store filled whole and sealed (`cte.claims`). The reader keeps
//! consuming the CTE's slot, which the driver opens zeroed for it (`Entry::skip_pulled`); the rows are the store's.
//! A data-modifying CTE runs to its end at the statement's end whatever its readers read (PostgreSQL's
//! ExecPostprocessPlan): the proto's DRAIN bit names its pulled set to drain_at_end. A pull's budget word is cleared
//! after each pull, so that run never stops early. A CTE that only reads a data-modifying one is not drained.
//! A row-locking CTE has the budget 1 whatever its facts say: PostgreSQL locks only the rows its readers reach. Its
//! lock rechecks in the IR (write/lockrows.rs), the newer version going into the store.
//! A CTE a rescan re-runs (its plan reads a parameter a nest's or a SubPlan's re-open changes), where PostgreSQL
//! clears the store and re-runs the plan lazily, has two forms. Eager (`eager`): the set's `m8_rerun` runs the CTE's
//! pipeline whole at every re-open, the store's count zeroed first (`eager_resets`), and no pull object is declared,
//! since a rerun member is its owner's. Only for a quiet plan, whose unread rows show nothing. Re-arm (`rearms`), when
//! the set re-runs the CTE's whole plan: the set's run re-arms the pull object (exec ops/ctescan/proto.rs
//! `rearm_ctes`) and every reader pulls lazily. Else refused. A recursive union's term set re-arms a CTE inside the
//! term so at every generation.
//! The store keeps only the columns some CteScan reads (decompose facts/demand/cte.rs), a cost choice. A reader's row
//! carries them at their attnos; a bare entry over another passes on as no cell (step/project.rs `carried`), any other
//! read of one is refused.
//! Refused by name: a CTE whose producer a pipeline outside it also reads (frame/program.rs), and a CTE whose rerun
//! set reads a once-run producer the pulls do not keep whole.
mod rearm;
pub(crate) use rearm::{rearm_set, rearmed_inner, rearms};

use core::cell::Cell as Once;

use gravity_abi::breaker::BreakerKind;
use gravity_decompose::ops::window::running::RunningDesc;
use gravity_decompose::ops::shared::append::AppendDesc;
use gravity_decompose::effects::Licence;
use gravity_decompose::graph::InitPlan;
use gravity_decompose::ops::shared::setop::{SetDesc, RECURSIVE_SET};
use gravity_decompose::ops::shared::subplan::SubLink;
use gravity_decompose::catalog::typefacts::{facts_of, TypeFacts};
use gravity_decompose::{Op, Source};
use gravity_ir::builder::FunctionBuilder;
use gravity_ir::{Block, HostFlags, IntBinOp, IntCond, Type, Value};
use gravity_kernels::ops::shared::object::entries as m8;
use gravity_program::protos::{Proto, ProtoKind};
use gravity_program::{Parallel, Pipeline, Reason as Why};
use mcx::{CollectIn, GrowIn, PgBox, PgVec};
use types_nodes::list::NodeList;

use crate::rerun::spool::rec::Rec;
use crate::face::end::EndMech;
use crate::face::kinds::{Face, KindId};
use crate::face::source::{SourceMech, WinConds};
use crate::frame::env::Env;
use crate::frame::frame::{EndMaker, SourceMaker, Win};
use crate::frame::open::{Base, OpenWord, OpenWords};
use crate::frame::px::{Late, Px, WordKey};
use crate::frame::row::{Carry, RowVals};
use crate::frame::stop::Exits;
use crate::graph::Gx;
use crate::admit::refusal::{Reason, ShapeWhy};
use crate::ops::shared::cte_reads::{reads, WINDOW};
use crate::ops::Table;
use crate::rep::CellRef;

pub(crate) const ROWS: Table = Table { kinds: &[(KindId::NestCte, &EndMaker(make_end)), (KindId::NestCte, &SourceMaker(make_source))], ..crate::ops::NONE };

crate::strategies! {
    /// An order-free reader of a store filled whole and sealed reads it by record claims on the statement's workers
    /// (`claimable`); off, every reader reads it on the leader.
    CTE_CLAIMS = 133, "cte.claims", Cte;
    /// A pulled CTE that may raise, whose pulled pipeline reads a breaker and calls no user or VOLATILE code, takes
    /// WINDOW rows a pull, a raise held (`batches`); off, it pulls as `Pull::One` or `Pull::Grow`.
    CTE_BATCH = 134, "cte.batch", Cte;
}

/// The words after the store's count, by index: the pull's budget, the rows it took, the end flag.
const W_BUDGET: u16 = 0;
const W_GOT: u16 = 1;
const W_DONE: u16 = 2;

use gravity_program::lives::CTE_DRAINED as DRAIN;

fn shape(node: i32, why: &'static str) -> ! {
    crate::refuse!(node, Reason::Shape { why: ShapeWhy(why) })
}

fn bug(node: i32, payload: &'static str) -> ! {
    crate::refuse!(node, Reason::Bug { payload })
}

/// Pipeline `k` and every pipeline feeding it (the CTE's plan, its producers and the rerun sets its plan reads).
pub(crate) fn fed<'g>(gx: &Gx<'g, '_>, k: usize) -> PgVec<'g, usize> {
    let (mut todo, mut seen) = (mcx::pg_vec![in gx.mcx; k], PgVec::new_in(gx.mcx));
    while let Some(p) = todo.pop() {
        if !seen.contains(&p) {
            seen.push_in(p);
            todo.extend_in(reads(gx, p));
        }
    }
    seen
}

/// Whether pipeline `k` or any pipeline feeding it has an op `hit` names.
pub(crate) fn feeds(gx: &Gx<'_, '_>, k: usize, hit: fn(&Op<'_>) -> bool) -> bool {
    fed(gx, k).into_iter().any(|p| gx.pipelines()[p].ops.iter().any(hit))
}

/// The eager form: CTE `k` (InitPlan `i`) is a member of one nest's or SubPlan's rerun set (not a recursive union's
/// term set) and of no other, its plan quiet (raise-free, no VOLATILE call, no row lock, no write) and holding no
/// recursive union's term, and every pipeline reading its store re-runs in that set after it. The licence of its run
/// ahead of its readers comes back.
pub(crate) fn eager(gx: &Gx<'_, '_>, k: usize, i: &InitPlan<'_>) -> Option<Licence> {
    let mut sets = gx.graph.reruns.iter().filter(|r| r.pipelines.contains(&(k as u16)));
    let (Some(r), None) = (sets.next(), sets.next()) else { return None };
    let quiet = crate::effects::visible::ctescan::quiet(gx, k, i) && !drains(gx, k);
    let ps = gx.pipelines();
    let readers = (0..ps.len()).filter(|&p| p != k && reads(gx, p).contains(&k));
    let inner = ps.inners().iter().any(|(_, q)| q.desc.consumes_from.contains(&gravity_program::LifeId(k as u16)));
    // run whole by the set, a recursive union's term would have its members run by both sets: it takes the re-arm form
    // (`rearms`)
    let term = fed(gx, k).into_iter().any(|q| gx.graph.reruns.iter().any(|t| t.plan_id == RECURSIVE_SET && t.pipelines.contains(&(q as u16))));
    let taken = r.plan_id != RECURSIVE_SET && quiet && !inner && !term && readers.into_iter().all(|p| p > k && r.pipelines.contains(&(p as u16)));
    taken.then(|| gravity_decompose::effects::unobservable(gravity_decompose::effects::Effects::NONE)).flatten()
}

/// CTE `k`'s producers run ahead in program order, at their own widths, and only its own pipeline is pulled
/// (`CTE_PRODUCERS_AHEAD`). Its plan is quiet, no rerun set re-runs the CTE or a producer, its plan holds no other CTE
/// and no recursive union's term, and every reader is a graph pipeline whose source is the CTE's store, which no rerun
/// set re-opens and no InitPlan or lazy build runs on demand: it pulls at its first row, where PostgreSQL too runs a
/// breaker producer whole. Else the whole plan is pulled, leader-serial. An InitPlan reader (a scalar SubPlan over the
/// CTE) is taken beside them when another reader is such a graph pipeline and reads the store whole (`whole`): that
/// one runs the producers whole where PostgreSQL's would. Each producer's slot is held through the CTE's last reader;
/// an InitPlan run later finds the store at its end and pulls no producer. `Some(licence)`: the run ahead of a quiet
/// plan; `Some(None)`: a plan that is not quiet runs at the statement's first fetch (`cte_whole_gate`'s
/// `first_fetch`), PostgreSQL's own point.
fn producers_ahead(px: &Px<'_, '_>, k: usize) -> Option<Option<Licence>> {
    let gx = px.gx;
    if fed(gx, k).len() <= 1 || !cte_whole_gate(gx, k, true, false, false) {
        return None;
    }
    let on = on_demand(gx);
    let readers = readers_of(gx, k);
    let pulls = |p: usize| reads_from_start(gx, k, p) && gx.pipelines()[p].desc.lazy_for < 0 && !on.contains(&p) && !gx.graph.reruns.iter().any(|r| r.pipelines.contains(&(p as u16)));
    if readers.iter().any(|p| on.contains(p)) && !readers.iter().any(|&p| pulls(p) && whole(px, p)) {
        return None;
    }
    let i = gx.graph.init_plans.iter().find(|i| i.pipeline as usize == k && matches!(i.link, SubLink::Cte))?;
    let quiet = crate::effects::visible::ctescan::quiet(gx, k, i);
    Some(quiet.then(|| gravity_decompose::effects::unobservable(gravity_decompose::effects::Effects::NONE)).flatten())
}

/// The licence of CTE `k`'s plan run from the statement's first fetch: `None` for a quiet plan (no proof needed), a
/// plan that acts, or one whose CteScan is not the first fetch.
fn first_fetch_exact(gx: &Gx<'_, '_>, k: usize) -> Option<Licence> {
    let i = gx.graph.init_plans.iter().find(|i| i.pipeline as usize == k && matches!(i.link, SubLink::Cte))?;
    if crate::effects::visible::ctescan::quiet(gx, k, i) {
        return None;
    }
    let proof = gravity_decompose::effects::Proof::first_fetch(gx.graph.stmt?, i.plan_id)?;
    gravity_decompose::effects::exact(gravity_decompose::effects::Effects::of_init_plan(i), proof).ok()
}

/// The graph pipeline at whose place in program order pipeline `k` runs at the earliest: its own, but for one a pulled
/// CTE's plan holds, which runs at the CTE's first reader. The innermost CTE with a store that is pulled decides; a
/// reader run on demand may pull at any time: `k`'s own place.
pub(crate) fn runs_at(px: &Px<'_, '_>, k: usize) -> usize {
    let (gx, ps) = (px.gx, px.gx.pipelines());
    let fills = fill_set(px);
    let on = on_demand(gx);
    let mut known: PgVec<'_, Option<usize>> = mcx::pg_vec![in gx.mcx; None; ps.len()];
    fn at(px: &Px<'_, '_>, fills: &[usize], on: &[usize], known: &mut [Option<usize>], k: usize) -> usize {
        crate::stack_check();
        let (gx, ps) = (px.gx, px.gx.pipelines());
        if let Some(Some(p)) = known.get(k) {
            return *p;
        }
        let mut place = || {
            let c = (k..ps.len()).find(|&c| stored(gx, c) && (c == k || fed(gx, c).contains(&k)))?;
            if fills.contains(&c) || c != k && (producers_ahead(px, c).is_some() || plan_late(px, c) != Late::No) {
                return None;
            }
            let mut first = usize::MAX;
            for r in readers_of(gx, c) {
                let r = if r < ps.len() { r } else { ps.inners().iter().nth(r - ps.len())?.0 .0 };
                if r <= c || on.contains(&r) || gx.graph.reruns.iter().any(|s| s.pipelines.contains(&(r as u16))) {
                    return None;
                }
                first = first.min(at(px, fills, on, known, r));
            }
            (first != usize::MAX).then_some(first)
        };
        let p = place().unwrap_or(k);
        if let Some(w) = known.get_mut(k) {
            *w = Some(p);
        }
        p
    }
    at(px, &fills, &on, &mut known, k)
}

/// The pipelines reading CTE `k`'s store (graph pipelines and embedded inners).
fn readers_of<'g>(gx: &Gx<'g, '_>, k: usize) -> PgVec<'g, usize> {
    (0..gx.pipelines().end()).filter(|&p| p != k && reads(gx, p).contains(&k)).collect_in(gx.mcx)
}

/// The pipelines an InitPlan that is no CTE runs on demand (a scalar SubPlan's: its reader may pull later, or never).
fn on_demand<'g>(gx: &Gx<'g, '_>) -> PgVec<'g, usize> {
    gx.graph.init_plans.iter().filter(|j| !matches!(j.link, SubLink::Cte)).flat_map(|j| fed(gx, j.pipeline as usize)).collect_in(gx.mcx)
}

fn reads_from_start(gx: &Gx<'_, '_>, k: usize, p: usize) -> bool {
    let ps = gx.pipelines();
    p < ps.len() && matches!(ps[p].source, Source::Breaker { slot } if gx.life_of(p, slot).is_some_and(|l| l.0 as usize == k))
}

/// Whether reader pipeline `p` reads its source whole: no LIMIT bound over it, no gate step in it.
fn whole(px: &Px<'_, '_>, p: usize) -> bool {
    let ps = px.gx.pipelines();
    let node = ps[p].node_ops.first().map_or(ps[p].node_id, |n| n.node_id);
    !matches!(px.request(node).bound, crate::frame::iface::Bound::Rows(_)) && !ps[p].ops.iter().any(|o| matches!(o, Op::Gate(_)))
}

/// The gate of `producers_ahead` and `fills_parallel`: CTE `k` is quiet (or the statement's first fetch with a plan
/// that neither acts nor locks), no rerun set touches it, its plan holds no other CTE, and every reader is a graph
/// pipeline sourced from its store that no rerun set, InitPlan or lazy build runs on demand. `demand`: a reader an
/// InitPlan runs on demand is taken too, so long as another reader is such a graph pipeline. A whole fill never takes
/// one: the InitPlan's members would take in the filled store's pipeline. `chain`: the plan may hold other CTEs
/// (`fill_set` asks that each of them fills ahead too). `loud`: a plan that may raise and is neither quiet nor the
/// first fetch passes when `cte.wholefill` licenses its run ahead (wholefill.rs `licensable`).
fn cte_whole_gate(gx: &Gx<'_, '_>, k: usize, demand: bool, chain: bool, loud: bool) -> bool {
    let Some(i) = gx.graph.init_plans.iter().find(|i| i.pipeline as usize == k && matches!(i.link, SubLink::Cte)) else { return false };
    let rerun = |p: usize| gx.graph.reruns.iter().any(|r| r.pipelines.contains(&(p as u16)));
    let ps = gx.pipelines();
    let on_demand = on_demand(gx);
    let lazy = |p: usize| ps[p].desc.lazy_for >= 0 || on_demand.contains(&p);
    let reader = |p: usize| p < ps.len() && !rerun(p) && !lazy(p) && reads_from_start(gx, k, p);
    let asks = |p: usize| demand && p < ps.len() && !rerun(p) && ps[p].desc.lazy_for < 0 && on_demand.contains(&p) && reads_from_start(gx, k, p);
    let readers = readers_of(gx, k);
    (loud || crate::effects::visible::ctescan::quiet(gx, k, i) || crate::effects::visible::ctescan::first_fetch(gx, k, i))
        && !drains(gx, k)
        && !rerun(k)
        && fed(gx, k).into_iter().filter(|&p| p != k).all(|p| p < ps.len() && !rerun(p) && (chain || !is_cte(gx, p)))
        && readers.iter().any(|&p| reader(p))
        && readers.iter().all(|&p| reader(p) || asks(p))
}

/// CTE `k` is filled whole in program order at its pipeline's width, into an owned spool, and never pulled
/// (`CTE_FILL_PARALLEL`): `cte_whole_gate`'s gate, every reader reads it whole (none streaming to a named cursor's
/// sink, unless the plan is quiet), so the fill runs only rows PostgreSQL's readers pull, and the statement neither
/// writes nor locks rows (no recheck reruns the fill). A plan holding other CTEs, or a reader in another CTE's plan,
/// when those CTEs fill ahead too (`fill_set`).
fn fills_parallel(px: &mut Px<'_, '_>, k: usize) -> bool {
    use crate::rerun::params::NestExt;
    if px.ext::<NestExt>(Face::Nest).is_none_or(|x| x.cte_fills.is_none()) {
        let set = fill_set(px);
        px.ext_mut::<NestExt>(Face::Nest).cte_fills = Some(set);
    }
    let fill = px.ext::<NestExt>(Face::Nest).and_then(|x| x.cte_fills.as_ref()).is_some_and(|s| s.contains(&k));
    // a plan that may raise, filled ahead of a reader streaming to the statement's sink, runs rows PostgreSQL never
    // pulls if that reader stops early. The program is served to a reader that takes every row (`Px::whole_read`); one
    // whose count shows only at its run (a SQL function's lazy row, an SPI execute's count) starts it again as a
    // partial reader, whose CTE is pulled
    if fill && stop_sees_fill(px.gx, k) {
        px.whole_read(k);
    }
    fill
}

/// A reader that stops early would see CTE `k`'s fill run past its stop: the plan is not quiet and a reader of its
/// store streams to the statement's sink.
fn stop_sees_fill(gx: &Gx<'_, '_>, k: usize) -> bool {
    let Some(i) = gx.graph.init_plans.iter().find(|i| i.pipeline as usize == k && matches!(i.link, SubLink::Cte)) else { return true };
    let sink = |p: usize| p != k && gx.end_kind(p) == crate::graph::EndKind::Sink && reads(gx, p).contains(&k);
    !crate::effects::visible::ctescan::quiet(gx, k, i) && (0..gx.pipelines().len()).any(sink)
}

/// The CTEs filled ahead: the greatest set whose every CTE passes `fills_alone` and holds in it each CTE its plan
/// holds and each CTE whose plan holds one of its readers. So a chain of `c_i AS (.. FROM c_{i-1})` runs as a sequence
/// of fills, where its pulls would nest one hosted lane per link (a chain of 34 ran past the 32 lanes). Dropping a CTE
/// that fails can only fail others, so the loop ends at the greatest fixpoint; a chain with one CTE out is pulled
/// whole.
fn fill_set(px: &Px<'_, '_>) -> Vec<usize> {
    let gx = px.gx;
    let mcx = px.mcx();
    let ctes: PgVec<'_, usize> = gx.graph.init_plans.iter().filter(|i| matches!(i.link, SubLink::Cte)).map(|i| i.pipeline as usize).collect_in(mcx);
    let mut set: Vec<usize> = ctes.iter().copied().filter(|&k| fills_alone(px, k)).collect(); // alloc: Program
    if set.is_empty() || ctes.len() == 1 {
        return set;
    }
    let plans: PgVec<'_, PgVec<'_, usize>> = ctes.iter().map(|&c| fed(gx, c)).collect_in(mcx);
    // each candidate's neighbours: the CTEs its plan holds, and the CTEs whose plans hold one of its readers
    let needs: PgVec<'_, (usize, PgVec<'_, usize>)> = ctes
        .iter()
        .zip(&plans)
        .filter(|(k, _)| set.contains(k))
        .map(|(&k, own)| {
            let readers = readers_of(gx, k);
            let held = |(&c, plan): (&usize, &PgVec<'_, usize>)| (c != k && (own.contains(&c) || readers.iter().any(|p| plan.contains(p)))).then_some(c);
            (k, ctes.iter().zip(&plans).filter_map(held).collect_in(mcx))
        })
        .collect_in(mcx);
    let mut on = mcx::pg_vec![in mcx; false; gx.pipelines().end()];
    loop {
        set.iter().for_each(|&k| on[k] = true);
        let kept: Vec<usize> = needs.iter().filter(|(k, near)| on[*k] && near.iter().all(|&c| on[c])).map(|n| n.0).collect(); // alloc: Program
        if kept.len() == set.len() {
            return set;
        }
        on.iter_mut().for_each(|o| *o = false);
        set = kept;
    }
}

/// `fills_parallel`'s test of CTE `k` alone: every condition but the CTE graph's (`fill_set`). Or a plan that may
/// raise whose run ahead `cte.wholefill` licenses, every reader reading it whole and none streaming to a named
/// cursor's sink.
fn fills_alone(px: &Px<'_, '_>, k: usize) -> bool {
    let gx = px.gx;
    // a write or a row lock reruns producers in its recheck (EvalPlanQual), which an owned spool sealed once cannot take
    if px.write_plan().is_some() || gx.graph.recheck {
        return false;
    }
    let loud = crate::ops::ctescan::wholefill::licensable(px, k);
    if !cte_whole_gate(gx, k, false, true, loud) || shared_with_a_set(gx, k) {
        return false;
    }
    reader_facts(px, k).is_some_and(|(quietly, whole, stops, early)| whole && (quietly || loud && !stops && !early))
}

/// Whether a hashed SubPlan's set that runs at its first probe holds one of CTE `k`'s readers and not all of them: the
/// filled store's pipeline would be a member of the set that another pipeline also reads.
fn shared_with_a_set(gx: &Gx<'_, '_>, k: usize) -> bool {
    let readers = readers_of(gx, k);
    (0..gx.pipelines().len()).filter(|&kb| crate::ops::subplan::hashed::on_demand(gx, kb)).any(|kb| {
        let set = gx.with_producers([kb]); // `fed` knows a union by its last arm alone
        readers.iter().any(|p| set.contains(p)) && !readers.iter().all(|p| set.contains(p))
    })
}

/// CTE `k`'s fill is `cte.wholefill`'s alone: the quiet gate refuses it, so its run ahead needs that road's licence
/// (wholefill.rs `license`).
fn wholefill_only(px: &Px<'_, '_>, k: usize) -> bool {
    !(cte_whole_gate(px.gx, k, false, true, false) && reader_facts(px, k).is_some_and(|(quietly, whole, _, _)| quietly && whole))
}

/// CTE `k`'s readers: whether its plan fills ahead quietly, whether every reader reads it whole, whether a reader
/// streams to a named cursor's sink, whether a reader may stop its read at a count; `None` for no CTE InitPlan.
fn reader_facts(px: &Px<'_, '_>, k: usize) -> Option<(bool, bool, bool, bool)> {
    let gx = px.gx;
    let ps = gx.pipelines();
    // a plan that may raise fills ahead of its readers only when no reader can raise first (PostgreSQL interleaves the
    // pulls)
    let readers: PgVec<'_, usize> = (0..ps.len()).filter(|&p| p != k && reads(gx, p).contains(&k)).collect_in(px.mcx());
    let i = gx.graph.init_plans.iter().find(|i| i.pipeline as usize == k && matches!(i.link, SubLink::Cte))?;
    // a named cursor's FETCH may stop the root's stream where PostgreSQL's CteScan has pulled the plan only one row
    // per miss
    let stops = |p: usize| gx.graph.partial && gx.end_kind(p) == crate::graph::EndKind::Sink;
    // a reader inside another CTE's plan is that CTE's pulled set's unless that CTE fills ahead too: the filled
    // store's pipeline would join the pulled set as a producer another pipeline also reads
    let whole_readers = readers.iter().all(|&p| whole(px, p));
    let stops = readers.iter().any(|&p| stops(p));
    let quietly = crate::effects::visible::ctescan::fills_ahead_quietly(gx, k, i, &readers[..], whole_readers, stops).is_some();
    let early = readers.iter().any(|&p| crate::ops::ctescan::wholefill::stops_early(gx, p));
    Some((quietly, whole_readers, stops, early))
}

/// Whether pipeline `p` is a CTE's (an InitPlan's `Cte` link fills its store).
pub(crate) fn is_cte(gx: &Gx<'_, '_>, p: usize) -> bool {
    gx.graph.init_plans.iter().any(|i| i.pipeline as usize == p && matches!(i.link, SubLink::Cte))
}

/// Whether pipeline `p` fills a CTE's own store. A CTE whose plan ends in a sort or a DISTINCT, read as that breaker's
/// rows (decompose `spool`), has none.
pub(crate) fn stored(gx: &Gx<'_, '_>, p: usize) -> bool {
    is_cte(gx, p) && gx.end_kind(p) == crate::graph::EndKind::Breaker(BreakerKind::Materialize)
}

/// Whether CTE `k` takes the eager form: a member of a rerun set, not re-armed.
fn rerun_member(gx: &Gx<'_, '_>, k: usize) -> bool {
    gx.graph.reruns.iter().any(|r| r.pipelines.contains(&(k as u16))) && !rearms(gx, k)
}

fn cte_of<'g, 'p>(px: &Px<'g, 'p>, k: usize, node: i32) -> &'g InitPlan<'p> {
    let gx = px.gx;
    let Some(i) = gx.graph.init_plans.iter().find(|i| i.pipeline as usize == k && matches!(i.link, SubLink::Cte)) else { bug(node, "a nest.cte face over no CTE") };
    if let Some(why) = crate::lifetime::cte::rerun_refused(gx, k, i) {
        shape(node, why);
    }
    i
}

/// A data-modifying CTE (its plan or a producer of it writes): drained at the statement's end. The walk stops at
/// another CTE's pipeline: a CTE that only reads a data-modifying one is not drained, since PostgreSQL's
/// ExecPostprocessPlan runs only the ModifyTable on.
pub(crate) fn drains(gx: &Gx<'_, '_>, k: usize) -> bool {
    let (mut todo, mut seen) = (mcx::pg_vec![in gx.mcx; k], PgVec::new_in(gx.mcx));
    while let Some(p) = todo.pop() {
        if !seen.contains(&p) && (p == k || !is_cte(gx, p)) {
            seen.push_in(p);
            todo.extend_in(reads(gx, p));
        }
    }
    seen.into_iter().any(|p| gx.pipelines()[p].ops.iter().any(|op| matches!(op, Op::Write(_))))
}

/// CTE pipeline `k` writes (with a RETURNING list) in its own pipeline and is pulled by its readers through the Cte
/// object, drained at the statement's end: not the eager form, its store's row its RETURNING projection, no Append
/// arm.
pub(crate) fn pulled_write(gx: &Gx<'_, '_>, k: usize) -> bool {
    let p = &gx.pipelines()[k];
    let writes = p.ops.iter().filter(|o| matches!(o, Op::Write(w) if w.cmd != gravity_program::Cmd::Select)).count();
    let returns = p.ops.iter().any(|o| matches!(o, Op::Write(w) if w.returning.is_some()));
    is_cte(gx, k) && !rerun_member(gx, k) && drains(gx, k) && writes == 1 && returns && matches!(p.ops.last(), Some(Op::Project(_))) && !p.ops.iter().any(crate::graph::is_arm)
}

/// The row the CTE's pipeline `k` hands its end: the entries of its LAST op, a projection; one before a later
/// row-changing op (a join's probe, a set function) is not the stored row.
pub(crate) fn cols<'g, 'p>(px: &Px<'g, 'p>, k: usize, node: i32) -> &'g NodeList<'p> {
    match px.gx.pipelines()[k].ops.last() {
        Some(Op::Project(cols)) => cols,
        _ => shape(node, "a stored CTE row whose pipeline does not end in its projection"),
    }
}

/// The CTE columns (1-based, ascending) CTE `k`'s store keeps, its row `ncols` wide: those some CteScan of the CTE
/// reads, or `None`, every column: a CteScan reading the whole row, a system column or an expression decompose does
/// not know, no CteScan of the CTE, the union being every column, or a recursive union's CTE.
pub(crate) fn kept<'g>(gx: &Gx<'g, '_>, k: usize, ncols: usize) -> Option<PgVec<'g, i16>> {
    let i = gx.graph.init_plans.iter().find(|i| i.pipeline as usize == k && matches!(i.link, SubLink::Cte))?;
    if gx.pipelines()[k].ops.iter().any(|o| matches!(o, Op::SetOp(SetDesc::Iter(_)))) {
        return None;
    }
    let (mut out, mut any) = (PgVec::new_in(gx.mcx), false);
    for r in gx.graph.cte_reads.iter().filter(|r| r.plan_id == i.plan_id) {
        any = true;
        for &a in r.cols? {
            if !out.contains(&a) {
                out.push_in(a);
            }
        }
    }
    out.sort_unstable();
    (any && out.len() < ncols && out.iter().all(|&a| a >= 1 && a as usize <= ncols)).then_some(out)
}

/// The columns reader pipeline `k`'s row carries when its source is a CteScan over a store `kept` narrows; `None` for
/// any other pipeline.
pub(crate) fn carried<'g>(gx: &Gx<'g, '_>, k: usize) -> Option<PgVec<'g, i16>> {
    let &Source::Breaker { slot } = &gx.pipelines()[k].source else { return None };
    let q = gx.life_of(k, slot)?.0 as usize;
    if q >= gx.graph.pipelines.len() || gx.spool_kind(q) != KindId::NestCte {
        return None;
    }
    let Some(Op::Project(cols)) = gx.pipelines()[q].ops.last() else { return None };
    kept(gx, q, cols.len())
}

/// The record of the columns `keep` names (`None`: every column).
fn kept_types<'g>(px: &Px<'g, '_>, node: i32, cols: &NodeList<'_>, keep: &[i16]) -> PgVec<'g, TypeFacts> {
    keep.iter().map(|&a| {
        let te = cols.iter().nth(a as usize - 1).and_then(|n| n.as_target_entry()).filter(|te| te.resno == a).unwrap_or_else(|| shape(node, "a stored CTE column out of resno order"));
        let typ = gravity_decompose::catalog::expr_type::type_of(te.expr).unwrap_or_else(|| gravity_decompose::catalog::expr_type::result_type(te.expr));
        facts_of(px.gx.facts, typ).unwrap_or_else(|| shape(node, "a stored CTE column whose type the catalog does not know"))
    }).collect_in(px.mcx())
}

/// The CTE's store and its object's words (handle, first extra word), declared once per CTE by its end or its first
/// reader.
fn object<'g>(px: &mut Px<'g, '_>, k: usize, node: i32) -> (Rec<'g>, Option<PgVec<'g, i16>>, u16, u16) {
    let cols = cols(px, k, node);
    let keep = kept(px.gx, k, cols.len());
    let find = |px: &Px<'g, '_>| match &keep {
        None => Rec::find(px, k, node, cols),
        Some(keep) => Rec::find_tfs(px, k, node, kept_types(px, node, cols, keep)),
    };
    let declare = |px: &mut Px<'g, '_>| match &keep {
        None => Rec::declare(px, k, k, node, cols, 3),
        Some(keep) => {
            let tfs = kept_types(px, node, cols, keep);
            Rec::declare_tfs(px, k, k, node, tfs, 3)
        }
    };
    if let Some(p) = px.protos.iter().find(|p| p.kind == ProtoKind::Cte && p.pipeline as usize == k) {
        let (h, x) = (p.words.base, p.arg as u16);
        return (find(px), keep, h, x);
    }
    // the store alone: the count word sits before the extra words (rerun/spool/rec.rs `declare`)
    if rerun_member(px.gx, k) {
        if let Some(p) = px.protos.iter().find(|p| p.kind == ProtoKind::Spool && p.peer as usize == k) {
            let x = p.words.base + 2;
            return (find(px), keep, 0, x);
        }
        let (rec, x) = declare(px);
        return (rec, keep, 0, x);
    }
    let (rec, x) = declare(px);
    let h = px.proto_words(1);
    let drain = if drains(px.gx, k) { DRAIN } else { 0 };
    let fill = fills_parallel(px, k);
    let rec = if fill { rec.owned(px, k) } else { rec };
    if fill && wholefill_only(px, k) {
        crate::ops::ctescan::wholefill::license(px, k, node);
    }
    let producers = if fill { None } else { producers_ahead(px, k) };
    // a plan running a node mapping read ahead under a recheck licence that a reader may pull first after a row left
    // (`Px::licensed_late`) runs its producers before any row can leave, under that licence. Where program order puts
    // the pull after an emitting pipeline (`Late::Ordered`) and they cannot, the statement refuses: the licence's
    // plan-order run could not answer. Where the lowering cannot time it (`Late::Unanswered`) it keeps the pull
    let producers = match (plan_late(px, k), producers) {
        (Late::No, p) => p,
        (Late::Ordered, None) => Some(Some(licensed_first(px, k).unwrap_or_else(|| shape(node, LICENSED_LATE)))),
        (Late::Ordered, Some(p)) if producers_first(px, k) => Some(p),
        (Late::Ordered, Some(_)) => shape(node, LICENSED_LATE),
        (Late::Unanswered, None) => licensed_first(px, k).map(Some),
        (Late::Unanswered, p) => p,
    };
    let ahead = match fill {
        true => gravity_program::protos::CTE_FILL_PARALLEL,
        false if producers.is_some() => gravity_program::protos::CTE_PRODUCERS_AHEAD,
        false => 0,
    };
    // the census of the forms every other CTE took; the road's own fill fired `lower.cte.wholefill`
    if crate::ops::ctescan::wholefill::road_on(px) && !(fill && wholefill_only(px, k)) {
        fires::fire(match (fill, producers.is_some()) {
            (true, _) => "lower.cte.wholefill.d3040", // shapecheck fire signal (D3336 A2 (iii)): D3040's own fill
            (false, true) => "lower.cte.wholefill.no.ahead", // shapecheck fire signal (D3336 A2 (iii)): producers ahead, the CTE pulled
            (false, false) => "lower.cte.wholefill.no.pulled", // shapecheck fire signal (D3336 A2 (iii)): the whole plan pulled
        });
    }
    // PostgreSQL 18.6 CteScanNext: the statement's first ExecProcNode reaches this CteScan first and pulls the CTE
    // plan there, where a breaker producer (ExecSort, MultiExecHash, agg_fill_hash_table) reads its input whole
    if let (Some(None), Some(l)) = (producers, first_fetch_exact(px.gx, k)) {
        fed(px.gx, k).into_iter().filter(|&q| q != k).for_each(|q| px.hold(q, &l));
    }
    // pulled from the statement's first fetch by readers that read it whole and raise nothing, the plan's rows and its
    // first error are the fill's
    if let (true, Some(l)) = (fill, first_fetch_exact(px.gx, k)) {
        fed(px.gx, k).into_iter().for_each(|q| px.hold(q, &l));
    }
    // a run ahead that no licence above covers holds `Px::accept`'s, each pipeline asked with what it runs (tracer
    // only; a held licence keeps its kind)
    if crate::frame::program::stamps_on() && (fill || producers.is_some()) {
        for q in fed(px.gx, k).into_iter().filter(|&q| fill || q != k) {
            let e = crate::effects::pipeline_effects(px.gx, px.arena, q, false);
            let _ = px.accept(q, e);
        }
    }
    // a drained CTE's rank, its plan id: the statement-end drain runs the higher first, as PostgreSQL's
    // es_auxmodifytables
    let rank = match drain {
        0 => 0,
        _ => px.gx.graph.init_plans.iter().find(|i| i.pipeline as usize == k && matches!(i.link, SubLink::Cte)).map_or(0, |i| (i.plan_id.clamp(0, 0xffff) as u64) << gravity_program::protos::CTE_RANK_SHIFT),
    };
    px.declare_proto(Proto::new(ProtoKind::Cte, k as u16).words(h, 1).arg(x as u64 | drain | ahead | rank));
    (rec, keep, h, x)
}

pub(crate) const LICENSED_LATE: &str = "a CTE whose plan reads a group or a window fill ahead under a recheck licence, first pulled where a row may already have left the statement (D4203)";

/// The latest road by which a reader may pull CTE `k`'s own plan, where it runs a node `Px::licensed_late` names. A
/// CTE read inside the plan answers for its own plan in its own lowering, so its pipelines are not asked here.
pub(crate) fn plan_late(px: &Px<'_, '_>, k: usize) -> Late {
    let gx = px.gx;
    let inner: PgVec<'_, usize> = fed(gx, k).into_iter().filter(|&c| c != k && is_cte(gx, c)).flat_map(|c| fed(gx, c)).collect_in(px.mcx());
    fed(gx, k).into_iter().filter(|q| !inner.contains(q)).map(|q| px.licensed_late(q, false)).max().unwrap_or(Late::No)
}

/// CTE `k`'s producers (its plan's pipelines but its own) all come before the statement's first emitting pipeline and
/// sit in no rerun set, its own pipeline in none either: run ahead in program order they finish before any row can
/// leave. None is another CTE's plan, and the CTE drains nothing.
fn producers_first(px: &Px<'_, '_>, k: usize) -> bool {
    let gx = px.gx;
    let ps = gx.pipelines();
    let body: PgVec<'_, usize> = fed(gx, k).into_iter().filter(|&p| p != k).collect_in(px.mcx());
    let rerun = |p: usize| gx.graph.reruns.iter().any(|r| r.pipelines.contains(&(p as u16)));
    let init = |q: usize| gx.graph.init_plans.iter().any(|i| i.pipeline as usize == q);
    let emits = |q: usize| !matches!(gx.end_kind(q), crate::graph::EndKind::Breaker(_)) && !init(q);
    let Some(&last) = body.iter().max() else { return false };
    !body.iter().any(|&p| p >= ps.len() || rerun(p) || is_cte(gx, p)) && !rerun(k) && !drains(gx, k) && !(0..=last).any(emits)
}

/// A CTE `Px::licensed_late` names and `producers_ahead` does not take runs its producers ahead in program order under
/// the recheck licence its mapping took. The node read ahead (a sorted group folding every group before it hands the
/// first on, where PostgreSQL's GroupAggregate streams them) then runs before any row can leave, so its error finds
/// nothing sent and the plan-order run answers (exec admit `recheck`). Pulled at a reader's first row instead, the
/// fold's error on a group PostgreSQL's reader never reaches would be the statement's. Neither the producers nor what
/// feeds them call user code (a PL raise can leave SPI state no plan-order run holds) nor hide a call from that class
/// in a statement that calls user code; the licence is asked with the statement's acting set (`Px::batch_effects`: a
/// VOLATILE call or a write anywhere denies it). `None`: refused by `LICENSED_LATE` on the `Late::Ordered` road,
/// pulled on `Late::Unanswered`.
fn licensed_first(px: &mut Px<'_, '_>, k: usize) -> Option<Licence> {
    use gravity_decompose::effects::{licence, Departure, Effects};
    let gx = px.gx;
    let body: PgVec<'_, usize> = fed(gx, k).into_iter().filter(|&p| p != k).collect_in(px.mcx());
    let user = |q: usize| crate::effects::fed_user_code(gx, q) || crate::effects::hides_user_code(gx, q) && crate::effects::statement_user_code(gx, px.arena);
    if !producers_first(px, k) || body.iter().any(|&q| user(q)) {
        return None;
    }
    let l = licence(px.batch_effects(Effects::RAISES), Departure::Ahead).ok()?;
    for &q in &body {
        px.licensed(q, &l);
        px.hold(q, &l);
    }
    Some(l)
}

fn word(b: &mut FunctionBuilder<'_>, env: &Env, w: u16) -> Value {
    b.load(Type::I64, env.params, w as i32 * 8)
}

fn set_word(b: &mut FunctionBuilder<'_>, env: &Env, w: u16, v: Value) {
    b.store(env.params, w as i32 * 8, v);
}

/// A CTE's filler or reader runs on the leader in the plan's order (the pull runs there).
fn serial(d: Pipeline, reason: Why) -> Pipeline {
    match d.is_eligible() {
        true => Pipeline { parallel: Parallel::Ineligible { site: d.driving_site, reason }, ..d },
        false => d,
    }
}

// ----- the end -----

struct CteEnd<'g> {
    rec: Rec<'g>,
    /// Filled whole at its pipeline's width into an owned spool, never pulled (no budget).
    fill: bool,
    /// A `cte.wholefill` fill a reader reads in the store's order: its own pipeline runs serial, so the store holds
    /// PostgreSQL's order.
    ordered: bool,
    /// The columns the store keeps (`kept`).
    keep: Option<PgVec<'g, i16>>,
    x: u16,
}

fn make_end<'g>(px: &mut Px<'g, '_>, k: usize) -> PgBox<'g, dyn EndMech + 'g> {
    let node = px.gx.pipelines()[k].node_id;
    cte_of(px, k, node);
    let (rec, keep, _, x) = object(px, k, node);
    eager_resets(px, k, x, node);
    let fill = px.protos.iter().any(|p| p.kind == ProtoKind::Cte && p.pipeline as usize == k && p.arg & gravity_program::protos::CTE_FILL_PARALLEL != 0);
    let ordered = fill && wholefill_only(px, k) && readers_of(px.gx, k).iter().any(|&p| !crate::effects::visible::ctescan::order_free(px.gx, p));
    mcx::pg_box_dyn!(px.mcx(), CteEnd { rec, fill, ordered, keep, x } => dyn EndMech + 'g)
}

const EAGER_STORE: &str = "a CTE's eager store count and pull words (D1385)";

/// PostgreSQL ExecReScanCteScan's `tuplestore_clear`: every run of the rerun set holding CTE `k` starts with the
/// store's count and its pull's words (from `x`) zero, stored by the owner just before each run (rerun/sets.rs
/// `Rerun::run`). The records' by-reference copies stay in the spool's arena to the statement's end: a value read from
/// them may be held above.
fn eager_resets(px: &mut Px<'_, '_>, k: usize, x: u16, node: i32) {
    let Some(set) = px.gx.graph.reruns.iter().position(|r| r.pipelines.contains(&(k as u16))) else { return };
    // a kept member runs at the set's first run only: its store would be cleared under its rows
    if px.gx.graph.kept.contains(&(k as u16)) {
        bug(node, "a CTE in its rerun set's kept members (D1385's eager form re-runs the CTE whole at every run)");
    }
    for w in [x - 1, x + W_BUDGET, x + W_GOT, x + W_DONE] {
        let place = crate::lifetime::Place::Param { off: w as i32 * 8, ty: Type::I64, init: 0 };
        let d = crate::lifetime::Declared { what: EAGER_STORE, scope: crate::lifetime::Scope::OwnerRun { set: set as u16 }, place };
        if px.lifetimes.declare(d).is_err() {
            bug(node, "a CTE's eager store words declared after its rerun set's owner captured its run, or in another role (D1385)");
        }
    }
}

impl<'g> EndMech for CteEnd<'g> {
    /// The row stored and counted; the pull's budget taken, a resumable stop after it. A zero budget (the
    /// statement-end drain) never stops.
    fn lower<'e>(&self, b: &mut FunctionBuilder<'_>, env: &mut Env<'e, '_>, row: &RowVals, _x: &Exits) -> Carry<'e> {
        match &self.keep {
            None => self.rec.append(b, env, row),
            Some(keep) => {
                let cells: PgVec<'_, Option<CellRef<'_>>> = keep.iter().map(|&a| row.col(a)).collect_in(env.mcx);
                self.rec.store(b, env, &cells[..], true);
            }
        }
        if self.fill {
            // no pull, no budget; the parameter words are read-only to the fill's workers
            let out = b.int_bin(IntBinOp::Add, row.carry.out, env.one);
            return Carry { out, accs: mcx::to_vec_in(&row.carry.accs[..], env.mcx) };
        }
        let got = word(b, env, self.x + W_GOT);
        let got = b.int_bin(IntBinOp::Add, got, env.one);
        set_word(b, env, self.x + W_GOT, got);
        let budget = word(b, env, self.x + W_BUDGET);
        let out = b.int_bin(IntBinOp::Add, row.carry.out, env.one);
        let carry = Carry { out, accs: mcx::to_vec_in(&row.carry.accs[..], env.mcx) };
        let (taken, set) = (b.icmp(IntCond::Uge, got, budget), b.icmp(IntCond::Ne, budget, env.zero));
        let (full, l_stop, l_on) = (b.int_bin(IntBinOp::And, taken, set), b.create_block(&[]), b.create_block(&[]));
        b.cond_br(full, (l_stop, &[]), (l_on, &[]));
        b.switch_to(l_stop);
        let st = b.iconst(Type::I64, gravity_abi::status::suspend(false));
        env.stop(b, &carry, row.next, st);
        b.switch_to(l_on);
        carry
    }

    /// One filler, in the plan's order; the owned fill at the pipeline's own width.
    fn pipeline_desc(&self, _px: &Px<'_, '_>, _k: usize, d: Pipeline) -> Pipeline {
        match self.fill && !self.ordered {
            true => d,
            false => serial(d, Why::Sink),
        }
    }
}

// ----- the reader -----

struct CteRows<'g> {
    rec: Rec<'g>,
    /// The columns the store keeps (`kept`), and the CTE row's width.
    keep: Option<(PgVec<'g, i16>, usize)>,
    h: u16,
    x: u16,
    pull: Pull,
    /// frame::iface's bound on the rows this reader reads: no pull goes past it.
    bound: Option<u64>,
    cursor: i32,
    win: Once<bool>,
    node: i32,
    /// The set ran the CTE whole before this reader: past the stored rows is the end (no pull).
    eager: bool,
    /// The fill's site, nominal, of a reader that reads a sealed store by record claims (`claimable`); `None` reads
    /// the store in one stream on the leader.
    chunks: Option<usize>,
    /// The fill's predicted rows (a claims reader's).
    rows: u64,
}

/// A claims reader's nominal driving site (exec reads no row through it, runner/plan.rs cuts it no claims): the fill's
/// (`q`, the CTE's pipeline), else the first site of the CTE's plan: a fill out of a group's table or a union's slot
/// has no site of its own.
fn fill_site(px: &Px<'_, '_>, q: usize) -> Option<usize> {
    px.pipeline_site(q).or_else(|| fed(px.gx, q).into_iter().find_map(|p| px.pipeline_site(p)))
}

/// Whether reader `k` of a sealed store may read it by record claims, on many workers: no row order changes what it
/// hands on. It ends in a hashed or plain fold whose result does not show the order of the rows (effects::visible
/// `wide_visible`) through filters, gates, projections and hash probes, or in a hash build through filters, gates and
/// projections with no visible call. A sort or top-k end stays serial: its run takes section ends only from a
/// claim-driven source or a wide emit (ops/sort/lower.rs `wide_row_end`), and a top's serial run under claims would
/// read a null run. No streamed group, merge join, window, set, SubPlan or append reads it: one may read the store's
/// order (PostgreSQL 17+ carries a CTE's pathkeys up to its CteScan); nor does the client's sink, whose row order is
/// the statement's.
fn claimable(gx: &Gx<'_, '_>, k: usize) -> bool {
    use gravity_decompose::join::JoinDesc;
    let ops = &gx.pipelines()[k].ops;
    if record_row(gx, k) {
        return false;
    }
    let plain = |op: &Op<'_>| matches!(op, Op::Filter(_) | Op::Gate(_) | Op::Project(_));
    let probe = |op: &Op<'_>| matches!(op, Op::Join(JoinDesc::Probe { .. }));
    match crate::frame::iface::end_breaker(gx, k) {
        Some(BreakerKind::HashAgg | BreakerKind::PlainAgg) => ops.iter().all(|o| plain(o) || probe(o)) && crate::effects::visible::wide_visible(gx, k).is_none(),
        Some(BreakerKind::HashBuild) => ops.iter().all(|o| plain(o) || matches!(o, Op::Join(JoinDesc::Build { .. }))) && crate::effects::visible::calls_visible(gx, k).is_none(),
        _ => false,
    }
}

/// Whether reader `k` makes a `record` whole row: it is blessed in the leader's record cache, which a pool thread does
/// not see ('record type has not been registered').
fn record_row(gx: &Gx<'_, '_>, k: usize) -> bool {
    let p = &gx.pipelines()[k];
    gx.graph.record_rows.iter().any(|r| r.node_id == p.node_id || p.node_ops.iter().any(|n| n.node_id == r.node_id))
}

/// The rows one pull asks of the CTE's plan.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pull {
    /// One row per miss (PostgreSQL's CteScanNext): a plan that calls user or VOLATILE code, locks rows or writes.
    One,
    /// A quiet plan: WINDOW rows.
    Window,
    /// WINDOW rows of a plan that may raise (`batches`): its producers run whole at the first pull whatever the
    /// budget, so only the pulled pipeline's rows run ahead of the readers, a raise among them held as `Grow`'s. The
    /// licence it runs ahead under.
    Batch(gravity_decompose::effects::Licence),
    /// A plan that may raise but runs no user or VOLATILE code, locks and writes nothing (`grows`): as many rows as
    /// are stored (1 at the first pull, so the store doubles), at most WINDOW. So its plan never runs further ahead of
    /// PostgreSQL's than the rows its readers have read, and a raise is held by the CTE object (exec ops/ctescan
    /// proto.rs `pull`) until a reader reads past the rows stored before it. The licence it runs ahead under
    /// (`grows`'s, or a quiet plan's).
    Grow(gravity_decompose::effects::Licence),
}

/// The CTE object's answer for an error it holds behind the rows its pull stored (exec ops/ctescan/proto.rs `HELD`).
const HELD: i64 = 2;

/// `Pull::Grow` for CTE `k` (InitPlan `i`), not quiet: the effects licence to run ahead (no VOLATILE call, no lock or
/// write; never in the plan-order run), where every pipeline of its pulled set and of the recursive union's term set
/// reads a table, an index or a bitmap of initdb's operators, a constant, a VALUES list or a slot through filters,
/// gates, projections, hash probes that fill no inner row, running window steps, set-operation steps and unpruned
/// union arms whose expressions hold no user code, no value of a user type and no VOLATILE call, with no group, ending
/// in a store (a producer in a hash table too). Anything else pulls one row per miss: user code's raise leaves SPI,
/// GUC or snapshot state the statement cannot hold, so no row of it may run ahead to be held.
fn grows(gx: &Gx<'_, '_>, k: usize, i: &InitPlan<'_>) -> Option<gravity_decompose::effects::Licence> {
    use crate::graph::EndKind;
    use gravity_decompose::join::JoinDesc;
    use types_nodes::jointype::JoinType;
    use types_nodes::Node;
    let still = |n: Node<'_>| !crate::effects::user_fn(gx, n) && !crate::effects::user_typed(gx, n) && !crate::effects::volatile(gx, n) && !crate::effects::volatile_check(gx, n);
    // denied in the plan-order run (`deny_all`); its recheck is not taken: the held error is raised where PostgreSQL
    // raises it, so no re-run repairs anything
    use gravity_decompose::effects::{licence, Departure, Effects};
    let own = Effects::of_init_plan(i);
    let acts = own.acts || drains(gx, k) || feeds(gx, k, |op| matches!(op, Op::Lock(_)));
    let l = licence(Effects { acts, ..own }, Departure::Ahead).ok()?;
    // the statement's one recursive union's term set, whichever CTE it is: checking more only fails closed
    let term = gx.graph.reruns.iter().filter(|r| r.plan_id == RECURSIVE_SET).flat_map(|r| r.pipelines.iter().map(|&m| m as usize));
    let grows = fed(gx, k).into_iter().chain(term).all(|q| {
        let p = &gx.pipelines()[q];
        let src = match &p.source {
            Source::Range { .. } | Source::Const | Source::Breaker { .. } => true,
            Source::Values { lists, .. } => lists.iter().all(still),
            Source::Index { indexid, keys, recheck, .. } => crate::effects::initdb_index(gx, *indexid, keys) && keys.iter().map(|x| x.value).chain(recheck.iter()).all(still),
            Source::Bitmap { plan, recheck, .. } => crate::effects::bitmap_all(plan, &|i, keys, _| crate::effects::initdb_index(gx, i, keys) && keys.iter().all(|x| still(x.value))) && recheck.iter().all(still),
            _ => false,
        };
        let end = matches!(gx.end_kind(q), EndKind::Sink | EndKind::Breaker(BreakerKind::Materialize)) || q != k && gx.end_kind(q) == EndKind::Breaker(BreakerKind::HashBuild);
        src && end && gx.group_at(q).is_none()
            && p.ops.iter().all(|op| match op {
                Op::Filter(n) | Op::Gate(n) => still(*n),
                Op::Project(l) => l.iter().all(still),
                Op::SetOp(_) => true,
                Op::Join(JoinDesc::Build { keys, .. }) => q != k && keys.iter().all(still),
                Op::Join(JoinDesc::Probe { jointype: JoinType::JOIN_INNER | JoinType::JOIN_LEFT | JoinType::JOIN_SEMI | JoinType::JOIN_ANTI, keys, clauses, qual, .. }) => keys.iter().chain(clauses.iter()).chain(qual.iter()).all(still),
                // its rows leave one behind the other: an error of the step's is held behind the rows before it
                Op::Running(w) => crate::effects::window_still(&w.win, &still),
                Op::Append(AppendDesc::Arm { prune: None, .. } | AppendDesc::Feed { .. }) => true,
                _ => false,
            })
    });
    if !grows {
        return None;
    }
    fires::fire("lower.cte.grow"); // shapecheck fire signal: a pulled CTE that may raise takes as many rows as are stored
    Some(l)
}

/// CTE `k` (InitPlan `i`) that may raise is pulled `WINDOW` rows at a time when the pipeline a pull runs reads a
/// breaker's slot and runs only filters, gates, projections and window steps that call no user or VOLATILE code and
/// hold no user-typed value, with no group of its own, ending in the store, and every aggregate whose final it
/// evaluates is a builtin plain one (`effects::builtin_plain_agg`: a numeric sum's overflow is all it may raise). Its
/// producers run whole at the first pull whatever the budget (driver `Entry::pull_nested`), as PostgreSQL's
/// HashAggregate, Sort or Hash read their input at their first call; a window step's buffer fills at the first pull or
/// by the window object's own budget (window/lower.rs `grows`). So only that pipeline's rows run ahead of the readers,
/// and a raise among them is held behind the rows stored before it. The licence is `grows`'s. One row per miss, the
/// 100,000 groups of a grouped CTE would cost a driver call each.
fn batches(gx: &Gx<'_, '_>, k: usize, i: &InitPlan<'_>) -> Option<Licence> {
    use crate::graph::EndKind;
    use gravity_decompose::effects::{licence, Departure, Effects};
    use types_nodes::Node;
    if crate::face::strategy::off().has(CTE_BATCH) {
        return None;
    }
    let still = |n: Node<'_>| !crate::effects::user_fn(gx, n) && !crate::effects::user_typed(gx, n) && !crate::effects::volatile(gx, n) && !crate::effects::volatile_check(gx, n);
    let p = &gx.pipelines()[k];
    let own = matches!(p.source, Source::Breaker { .. })
        && gx.group_at(k).is_none()
        && matches!(gx.end_kind(k), EndKind::Sink | EndKind::Breaker(BreakerKind::Materialize))
        && p.ops.iter().all(|op| match op {
            Op::Filter(n) | Op::Gate(n) => still(*n),
            Op::Project(l) => l.iter().all(still),
            Op::Window(w) | Op::Running(RunningDesc { win: w, .. }) => crate::effects::window_still(w, &still),
            _ => false,
        });
    let finals = || fed(gx, k).into_iter().filter(|&q| q != k).all(|q| gx.group_at(q).is_none_or(|g| g.aggs.iter().all(|a| crate::effects::builtin_plain_agg(a.node))));
    if !own || !finals() {
        return None;
    }
    let e = Effects::of_init_plan(i);
    let acts = e.acts || drains(gx, k) || feeds(gx, k, |op| matches!(op, Op::Lock(_)));
    let l = licence(Effects { acts, ..e }, Departure::Ahead).ok()?;
    fires::fire("lower.cte.batch"); // shapecheck fire signal (D3256): a pulled CTE takes WINDOW rows a pull
    Some(l)
}

fn make_source<'g>(px: &mut Px<'g, '_>, k: usize) -> PgBox<'g, dyn SourceMech + 'g> {
    let gx = px.gx;
    let p = &gx.pipelines()[k];
    let &Source::Breaker { slot } = &p.source else { bug(p.node_id, "a CteScan that reads no slot") };
    let Some(life) = gx.life_of(k, slot) else { bug(p.node_id, "a CteScan over no CTE's slot") };
    let q = life.0 as usize;
    let cte = cte_of(px, q, p.node_id);
    let pull = match crate::effects::visible::ctescan::quiet(gx, q, cte) {
        true => Pull::Window,
        false => batches(gx, q, cte).map(Pull::Batch).or_else(|| grows(gx, q, cte).map(Pull::Grow)).unwrap_or(Pull::One),
    };
    let node = p.node_ops.first().map_or(p.node_id, |n| n.node_id);
    let bound = match px.request(node).bound {
        crate::frame::iface::Bound::Rows(r) => Some(r),
        _ => None,
    };
    // the bound counts the CteScan's output, and its own qual drops stored rows the bound never counts: capped, a
    // filter under a LIMIT would pull one row (one recursive generation) a pull, so its pulls grow with the store
    // instead
    let own = p.node_ops.get(1).map_or(p.ops.len(), |n| n.first_op as usize);
    let (pull, bound) = match bound {
        Some(_) if p.ops[..own.min(p.ops.len())].iter().any(|o| matches!(o, Op::Filter(_))) => (match pull {
            Pull::Window => gravity_decompose::effects::unobservable(gravity_decompose::effects::Effects::NONE).map_or(pull, Pull::Grow),
            Pull::Batch(l) => Pull::Grow(l),
            p => p,
        }, None),
        b => (pull, b),
    };
    if matches!(pull, Pull::Batch(_)) {
        // `batches` fires lower.cte.batch when it grants the licence; this one fires only where the reader keeps
        // `Pull::Batch`
        fires::fire("cte.batch");
    }
    let (rec, keep, h, x) = object(px, q, p.node_id);
    let all = px.gx.never_null(q, cols(px, q, p.node_id));
    let rec = rec.never(match &keep {
        None => all,
        Some(keep) => keep.iter().enumerate().filter(|&(c, &a)| c < 64 && a <= 64 && all >> (a - 1) & 1 != 0).fold(0, |m, (c, _)| m | 1 << c),
    });
    let keep = keep.map(|keep| (keep, cols(px, q, p.node_id).len()));
    let cursor = px.frame_word(WordKey::Open { face: Face::Source, k, j: u64::MAX, i: 0 }) as i32 * 8;
    let filled = px.protos.iter().any(|c| c.kind == ProtoKind::Cte && c.pipeline as usize == q && c.arg & gravity_program::protos::CTE_FILL_PARALLEL != 0);
    // a sealed store's order-free reader claims record ranges of it, as gsets_spool.rs's readers do; or a reader into
    // a sort's runs (wholefill.rs `sort_reader`), each claim filling its own run, sealed at its section end
    let sort_ok = || !record_row(gx, k) && crate::ops::ctescan::wholefill::sort_reader(px, k);
    // a pull-form merge's arm is read one row at a time, in order (ops/append/merge_pull.rs)
    let pulled = crate::props::Merge::of_arm(gx, k).is_some_and(|m| crate::props::merge_pull(gx, &m));
    let chunks = fill_site(px, q).filter(|_| filled && !pulled && rec.is_owned() && k < gx.pipelines().len() && !crate::face::strategy::off().has(CTE_CLAIMS) && (claimable(gx, k) || sort_ok()));
    let sorts = chunks.is_some() && !claimable(gx, k);
    if sorts {
        px.wide.push_in(k);
        fires::fire("lower.cte.wholefill.sort"); // shapecheck fire signal (D3336 A2 (iii)): a CTE reader's sort filled by record claims
    }
    if chunks.is_some() {
        let (rh, _) = rec.words();
        px.declare_proto(Proto::new(ProtoKind::SpoolChunks, k as u16).peer(q as u16).words(rh, 1));
        fires::fire("lower.cte.claims"); // shapecheck fire signal (D3256): a CTE reader reads its sealed store by record claims
        fires::fire("cte.claims"); // the road's own name, apart from cte.batch's in this file
    }
    let rows = gx.pipelines()[q].desc.predicted_rows;
    mcx::pg_box_dyn!(px.mcx(), CteRows { rec, keep, h, x, pull, bound, cursor, win: Once::new(false), node: p.node_id, eager: rerun_member(gx, q) || filled, chunks, rows } => dyn SourceMech + 'g)
}

impl<'g> CteRows<'g> {
    /// This claim's records `[lo, hi)`, both clamped to the sealed count: a whole run's is `[0, u64::MAX)`, a section
    /// end's `[u64::MAX, u64::MAX)`, no record.
    fn claim(&self, b: &mut FunctionBuilder<'_>, env: &Env) -> (Value, Value) {
        let n = self.rec.count(b, env);
        let lo = b.load(Type::I64, env.ctx, gravity_abi::ctx::hdr::CLAIM_LO as i32);
        let hi = b.load(Type::I64, env.ctx, gravity_abi::ctx::hdr::CLAIM_HI as i32);
        let (lo_past, hi_past) = (b.icmp(IntCond::Ugt, lo, n), b.icmp(IntCond::Ugt, hi, n));
        (b.select(lo_past, n, lo), b.select(hi_past, n, hi))
    }

    /// The rows this pull asks for (`Pull`; `n` the stored count, `cur` the read pointer at it), never past `bound`.
    fn budget(&self, b: &mut FunctionBuilder<'_>, env: &Env, n: Value, cur: Value) -> Value {
        let w = b.iconst(Type::I64, WINDOW);
        let v = match self.pull {
            Pull::One => return b.iconst(Type::I64, 1),
            Pull::Window | Pull::Batch(_) => w,
            Pull::Grow(_) => {
                let g = b.icmp(IntCond::Sgt, n, env.one);
                let g = b.select(g, n, env.one);
                let over = b.icmp(IntCond::Sgt, g, w);
                b.select(over, w, g)
            }
        };
        let Some(r) = self.bound else { return v };
        let r = b.iconst(Type::I64, i64::try_from(r).unwrap_or(i64::MAX));
        let rem = b.int_bin(IntBinOp::Sub, r, cur);
        let low = b.icmp(IntCond::Slt, rem, env.one);
        let rem = b.select(low, env.one, rem);
        let over = b.icmp(IntCond::Sgt, v, rem);
        b.select(over, rem, v)
    }

    /// The window of stored rows from the read pointer `cur` (`l_win`'s parameter: the stored count).
    fn window(&self, b: &mut FunctionBuilder<'_>, l_win: Block, cur: Value) -> Win {
        b.switch_to(l_win);
        let total = b.block_params(l_win)[0];
        self.win.set(true);
        let w = b.iconst(Type::I64, WINDOW);
        let far = b.int_bin(IntBinOp::Add, cur, w);
        let past = b.icmp(IntCond::Sgt, far, total);
        let end = b.select(past, total, far);
        Win { cursor: cur, end, facts: WinConds::default() }
    }
}

impl<'g> SourceMech for CteRows<'g> {
    fn open_words(&self, w: &mut OpenWords) {
        w.declare(OpenWord::open("nest.cte read pointer", Base::Words, self.cursor, Type::I64, 0));
    }

    fn open(&self, _b: &mut FunctionBuilder<'_>, env: &mut Env) -> Value {
        env.zero
    }

    /// PostgreSQL CteScanNext: the stored rows past the read pointer, else one pull of the CTE, else the end. A claims
    /// reader reads its claim's records from the resume position, at most WINDOW.
    fn next_window(&self, b: &mut FunctionBuilder<'_>, env: &mut Env, l_eof: Block) -> Win {
        if self.chunks.is_some() {
            let (lo, hi) = self.claim(b, env);
            let at = crate::frame::resume::resume_pos(b, env);
            let cur = b.int_bin(IntBinOp::Add, lo, at);
            let (done, l_go) = (b.icmp(IntCond::Sge, cur, hi), b.create_block(&[]));
            b.cond_br(done, (l_eof, &[env.zero]), (l_go, &[]));
            b.switch_to(l_go);
            self.win.set(true);
            let w = b.iconst(Type::I64, WINDOW);
            let far = b.int_bin(IntBinOp::Add, cur, w);
            let lt = b.icmp(IntCond::Slt, far, hi);
            let end = b.select(lt, far, hi);
            return Win { cursor: cur, end, facts: WinConds::default() };
        }
        let cur = env.load_word(b, self.cursor);
        let n = self.rec.count(b, env);
        let (more, l_win, l_past) = (b.icmp(IntCond::Slt, cur, n), b.create_block(&[Type::I64]), b.create_block(&[]));
        b.cond_br(more, (l_win, &[n]), (l_past, &[]));
        b.switch_to(l_past);
        if self.eager {
            b.br(l_eof, &[env.zero]);
            return self.window(b, l_win, cur);
        }
        let done = word(b, env, self.x + W_DONE);
        let (ended, l_pull) = (b.icmp(IntCond::Ne, done, env.zero), b.create_block(&[]));
        b.cond_br(ended, (l_eof, &[env.zero]), (l_pull, &[]));
        b.switch_to(l_pull);
        let budget = self.budget(b, env, n, cur);
        set_word(b, env, self.x + W_BUDGET, budget);
        set_word(b, env, self.x + W_GOT, env.zero);
        let f = b.declare_host_once("m8_cte_pull", &[Type::Ptr, Type::I64, Type::I64], Some(Type::I64), m8::m8_cte_pull as *const () as usize, HostFlags { touches_memory: true, may_error: true, ..HostFlags::default() });
        let hv = word(b, env, self.h);
        let r = b.call_host(f, &[env.ctx, hv, budget], Some(Type::I64)).expect("m8_cte_pull returns its status");
        set_word(b, env, self.x + W_BUDGET, env.zero); // the statement-end drain of a data-modifying CTE runs unbudgeted
        // below zero: the pull's error (the host stashed it), raised inside the reader's read
        let (bad, l_bad, l_ok) = (b.icmp(IntCond::Slt, r, env.zero), b.create_block(&[]), b.create_block(&[]));
        b.mark_cold(l_bad);
        b.cond_br(bad, (l_bad, &[]), (l_ok, &[]));
        b.switch_to(l_bad);
        let e = b.iconst(Type::I64, gravity_abi::status::raise::bit(gravity_abi::status::raise::HOST) as i64);
        b.br(env.l_raise, &[e]);
        b.switch_to(l_ok);
        // 1: the CTE ended (sticky: later reads never pull)
        let ended = b.icmp(IntCond::Eq, r, env.one);
        let old = word(b, env, self.x + W_DONE);
        let flag = b.select(ended, env.one, old);
        set_word(b, env, self.x + W_DONE, flag);
        let n2 = self.rec.count(b, env);
        let more = b.icmp(IntCond::Slt, cur, n2);
        let l_none = b.create_block(&[]);
        b.cond_br(more, (l_win, &[n2]), (l_none, &[]));
        // HELD with no row stored before the error: a second pull answers the held error now (straight-line, no loop)
        b.switch_to(l_none);
        let h = b.iconst(Type::I64, HELD);
        let (held, l_again) = (b.icmp(IntCond::Eq, r, h), b.create_block(&[]));
        b.mark_cold(l_again);
        b.cond_br(held, (l_again, &[]), (l_eof, &[env.zero]));
        b.switch_to(l_again);
        let r2 = b.call_host(f, &[env.ctx, hv, budget], Some(Type::I64)).expect("m8_cte_pull returns its status");
        let bad2 = b.icmp(IntCond::Slt, r2, env.zero);
        b.cond_br(bad2, (l_bad, &[]), (l_eof, &[env.zero]));
        self.window(b, l_win, cur)
    }

    /// Stored row `j` (by reference: the store's copy, alive to the statement's end); a narrowed store's cells at
    /// their CTE columns' attnos.
    fn row<'e>(&self, b: &mut FunctionBuilder<'_>, env: &mut Env<'e, '_>, _win: &Win, j: Value, carry: Carry<'e>, next: Value) -> RowVals<'e> {
        if !self.win.get() {
            bug(self.node, "a CTE row before its window");
        }
        let mut row = self.rec.read(b, env, j, carry, next);
        if let Some((keep, n)) = &self.keep {
            let mut cols = mcx::pg_vec![in env.mcx; None; *n];
            for (i, &a) in keep.iter().enumerate() {
                cols[a as usize - 1] = Some(i as u16);
            }
            row.cols = cols;
        }
        row
    }

    fn write_back(&self, b: &mut FunctionBuilder<'_>, env: &mut Env, cur: Value, _out: Value) {
        if self.chunks.is_some() {
            let lo = self.claim(b, env).0;
            let at = b.int_bin(IntBinOp::Sub, cur, lo);
            crate::frame::resume::write_pos(b, env, at);
            return;
        }
        env.store_word(b, self.cursor, cur);
    }

    /// The fill's site (exec reads no row through it).
    fn nominal_site(&self, _px: &Px<'_, '_>) -> Option<usize> {
        self.chunks
    }

    /// On the leader, as the pull, but for a claims reader of a sealed store. The CTE's slot stays consumed: the
    /// driver keeps it for the readers, opened zeroed as the producer order steps past the deferred plan
    /// (`Entry::skip_pulled`, exec v4/m8_cte.rs `pull_readers`).
    fn pipeline_desc(&self, px: &Px<'_, '_>, k: usize) -> Pipeline {
        let d = px.gx.pipelines()[k].desc;
        match self.chunks {
            // a claims reader the leader keeps (a pool-unsafe call) reads its claim whole there; a sort's end then
            // seals its run itself (`RunEnd::kept_serial`)
            Some(_) if crate::table::emit_group::kept_on_leader(px, k) => serial(d, Why::Host),
            Some(s) => Pipeline { parallel: Parallel::Eligible, driving_site: s as i16, predicted_rows: self.rows, ..d },
            None => serial(d, Why::Host),
        }
    }
}
