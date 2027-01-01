//! EvalPlanQual over the relations a write or a lock joins. PostgreSQL marks every non-target relation of an UPDATE /
//! DELETE (and every one a SELECT ... FOR UPDATE OF does not lock) ROW_MARK_REFERENCE and carries its row's ctid as
//! the junk column `ctid{rowmarkId}`. When the target row was updated meanwhile, it reruns the plan with the target's
//! newest version and each marked row refetched by that ctid, the exact version the join read, never its newest one.
//! Here each marked relation's junk ctid is stored, before the host call, in a RowOf site of the site that scans it
//! (`store`). The leader's recheck (exec epq.rs, driver `Entry::recheck`) substitutes every site (the target's newest
//! version, the others at these positions), reruns the producers, now of one row each, and then the stopped pipeline.
//! Admitted (`sites`) when the rechecking pipeline is the program's emit and every other pipeline is a producer whose
//! source is one marked relation's own heap scan, or one of these:
//! - A ROW_MARK_COPY row travels whole (`wholerow{rowmarkId}`): `store` keeps its datum in the scan's copy site, and the
//!   recheck's VALUES source, or a subquery's copy entry (`copy_row.rs`), emits that one row (`POS_COPY`). The producers
//!   only such a subquery reads never rerun.
//! - A marked relation the rechecking pipeline scans itself keeps its row in a late `SiteKind::RowOf` site: the scan
//!   site's own `pos` is its window's base and resume point.
//! - So does one an INNER nested loop's inner scans (`sites_in` with `inners`, `nest_joins`): every relation of the nest's
//!   outer side is substituted, so the inner opens once over its substituted source, whose keys and quals recheck the row.
//! - A data-modifying CTE nothing reads is no product the recheck reads (`drained`).
//!
//! Everything else is refused by name: a COPY mark on a function / table function row or a ProjectSet subquery, a
//! product of any other kind, a marked relation none of these scans.
mod copy_inner;
pub use copy_inner::{nest_copy, nest_copy_scan, nest_values};
pub(crate) use copy_inner::{enters_copy, lock_values_nest, lock_values_spool};
use copy_inner::{lock_copy, lock_values, producer_copy};

use gravity_abi::ctx::{site_off, POS_ROW, POS_VALID};
use gravity_abi::site::site;
use gravity_decompose::ops::window::running::RunningDesc;
use gravity_decompose::catalog::typefacts::{self, TypeFacts};
use gravity_decompose::ops::shared::modifytable::RowMark;
use gravity_decompose::ops::shared::append::AppendDesc;
use gravity_decompose::join::JoinDesc;
use gravity_decompose::ops::shared::srf::SrfPlace;
use gravity_decompose::{Am, Op, Source};
use gravity_ir::builder::FunctionBuilder;
use gravity_ir::{ConvOp, IntBinOp, Type};
use gravity_program::{LockKind, SiteDesc};
use std::cell::Cell;
use std::rc::Rc;
use mcx::{CollectIn, GrowIn, Mcx, PgVec};

use crate::face::kinds::{Face, KindId};
use types_nodes::jointype::JoinType;
use types_nodes::plannodes::RowMarkType;

use crate::cell::TIDOID;

const RECORDOID: u32 = 2249;
use crate::frame::env::Env;
use crate::frame::px::{Px, WordKey};
use crate::graph::Gx;
use crate::frame::row::RowVals;
use crate::admit::refusal::{Reason, ShapeWhy};

pub const COPY_MARK: ShapeWhy = ShapeWhy("a write or lock whose ROW_MARK_COPY relation is no VALUES, subquery, function or table function scan");
pub const EMIT_ONLY: ShapeWhy = ShapeWhy("a rechecking write or lock in a pipeline that produces for another (D655: the recheck reruns the producers, then the emit)");
pub const SWAPPED: ShapeWhy = ShapeWhy("a marked relation whose scan a join.buildside swap moved to another pipeline (D655)");
pub const REJOINED: ShapeWhy = ShapeWhy("a MERGE with other than WHEN MATCHED actions, or a RETURNING list reading a column of another relation than the union's subquery, over a flattened UNION ALL whose members the recheck scans again (PostgreSQL reads the ORIGINAL plan row: D3641)");

/// The scan site, the relation, and the child projection's `ctid{rowmarkId}` column; for a COPY mark (`copy`) its copy
/// site, its `wholerow{rowmarkId}` column and that column's type facts.
#[derive(Clone, Debug)]
pub struct MarkPos {
    pub site: Rc<Cell<usize>>,
    pub relid: u32,
    pub col: i16,
    pub copy: Option<TypeFacts>,
    /// The rechecking pipeline's own scan; `site` is its marked-row site.
    pub own: bool,
    /// Its row may be null-extended by an outer join in any pipeline (an ANTI probe's inner always is): `store`.
    pub null_empty: bool,
    /// The scan site `site` (a RowOf site) is of; a lock's stop names it (its newest version).
    pub of: Option<usize>,
}

/// Their positions, and the `tid` type's facts their junk columns are read by.
#[derive(Debug)]
pub struct Marks<'g> {
    pub pos: PgVec<'g, MarkPos>,
    pub tid: Option<TypeFacts>,
    /// Per position the `tableoid{rowmarkId}` column of the family whose child it is (0: never gated). A mark whose
    /// relation is not the row's tableoid stores the empty position, as ExecLockRows' inactive child gives
    /// EvalPlanQual no test tuple. A lock's family and a REFERENCE family beside it each gate on their own column.
    pub gate: Option<(TypeFacts, PgVec<'g, i16>)>,
    /// Scan sites whose position `store` clears, so that the recheck scans them whole, as the statement did: a
    /// flattened UNION ALL's members, a de-duplicated producer's nest inners.
    pub rescan: PgVec<'g, Rc<Cell<usize>>>,
}

impl<'g> Marks<'g> {
    pub fn none(mcx: Mcx<'g>) -> Marks<'g> {
        Marks { pos: PgVec::new_in(mcx), tid: None, gate: None, rescan: PgVec::new_in(mcx) }
    }
}

/// The marks' positions for pipeline `k`'s write or lock (`target`: the result or locked relation), made after the
/// producers: none when `k` reads no product. A lock over several marks names no target: every locked relation's row
/// is a position too (write/lock_marks.rs locks at it).
pub fn sites<'g>(px: &mut Px<'g, '_>, k: usize, node: i32, marks: &[RowMark], target: &dyn Fn(u32) -> bool) -> Marks<'g> {
    sites_in(px, k, node, marks, target, false)
}

/// `inners`: a marked relation a nest inner scans is positioned at that inner's site.
pub fn sites_in<'g>(px: &mut Px<'g, '_>, k: usize, node: i32, marks: &[RowMark], target: &dyn Fn(u32) -> bool, inners: bool) -> Marks<'g> {
    let gx = px.gx;
    let mcx = px.mcx();
    crate::rerun::epq::sub_lock::runner_check(gx, k, node); // lockrows SUBLOCK: the recheck node never locks again (D604)
    // no product: the recheck substitutes the pipeline's own sites; a nest inner's marked row is stored at its RowOf
    // site, and a MERGE's own COPY row is the one row the recheck enters with (`copy_pos`)
    let others: PgVec<'_, &RowMark> = marks.iter().filter(|m| !m.parent && !target(m.rti)).collect_in(mcx);
    let write = gx.pipelines()[k].ops.iter().any(|o| matches!(o, Op::Write(_)));
    let merge = gx.pipelines()[k].ops.iter().any(|o| matches!(o, Op::Write(w) if w.cmd == gravity_program::Cmd::Merge));
    // or a write's COPY row entering in such a nest's inner (a view's OFFSET 0 subquery a rule's OLD reads), or a row
    // lock's held by a nest's VALUES inner
    let nested = inners && others.iter().any(|m| if m.mark == RowMarkType::ROW_MARK_COPY { write && nest_copy(gx, k, m).is_some() || lock_values(gx, k, m).or_else(|| lock_copy(gx, k, m)).is_some() } else { nest_scan(gx, k, m).is_some() });
    // or an UPDATE / DELETE over a nested loop (nest_write.rs `dml`): its outer's own COPY row or REFERENCE-marked
    // scan
    let nest = gx.pipelines()[k].ops.iter().any(|o| matches!(o, Op::Write(w) if crate::ops::modifytable::nest_write::dml_form(gx, k, w).is_some()));
    // or a MERGE over a nested loop whose outer is a REFERENCE-marked relation's own heap scan: its row is refetched
    // at its junk ctid, the one row the recheck's outer yields
    let own_ref = merge && others.iter().any(|m| nest_ref(gx, k, m));
    // a write or lock beside the data-modifying CTE nothing reads reads none of its pipelines, which run after the
    // statement's own
    let reads = crate::ops::modifytable::post::reads_product(gx, k);
    if !reads && !nested && !own_ref && !(merge && others.iter().any(|m| m.mark == RowMarkType::ROW_MARK_COPY && own_copy(gx, k, m.rti)) || nest && !others.is_empty()) {
        return Marks::none(mcx);
    }
    let Some(tid) = typefacts::facts_of(gx.facts, TIDOID) else { crate::refuse!(node, Reason::Bug { payload: "the tid type the catalog does not know" }) };
    if gx.pipelines()[k].desc.produces().is_some() {
        shape(node, EMIT_ONLY);
    }
    let mut out: PgVec<'_, MarkPos> = mcx::reserved_in(others.len(), mcx);
    let mut made: PgVec<'_, usize> = mcx::reserved_in(others.len(), mcx);
    let mut skip: PgVec<'_, usize> = PgVec::new_in(mcx);
    // a write joined to parents' children: each family is gated on its own tableoid{rowmarkId} column
    let families = if write { write_families(marks).unwrap_or_default() } else { Vec::new() }; // alloc: Program
    let child = |m: &RowMark| families.iter().any(|&(top, _)| !m.parent && m.prti == top);
    // any REFERENCE child of an isParent mark is gated on its family's column (0: none, never gated)
    let kin_col = |m: &RowMark| if m.prti != m.rti && !m.parent && m.lock == LockKind::None && m.mark == RowMarkType::ROW_MARK_REFERENCE { m.toid_col } else { 0 };
    let arm_write = |q: usize| gx.pipelines()[q].ops.iter().any(|o| matches!(o, Op::Append(AppendDesc::Arm { .. }))) && gx.pipelines()[q].ops.iter().any(|o| matches!(o, Op::Write(_)));
    let mut kin: PgVec<'_, bool> = mcx::reserved_in(others.len(), mcx);
    let mut entry_own = false;
    let wd = gx.pipelines()[k].ops.iter().find_map(|o| if let Op::Write(w) = o { Some(w) } else { None });
    let members = wd.map_or(&[][..], |w| w.copy_arms);
    let settled = gx.pipelines()[k].ops.iter().find_map(|o| if let Op::Write(w) = o { crate::ops::modifytable::update_built::copied_settled(gx, k, w) } else { None });
    let one = gx.pipelines()[k].ops.iter().any(|o| matches!(o, Op::Write(w) if crate::ops::modifytable::update_built::copied_one(gx, k, w)));
    let mut lone = false;
    let mut rescan: PgVec<'_, Rc<Cell<usize>>> = PgVec::new_in(mcx);
    // every COPY mark's copy entry, each read below its boundary no rerun
    let mut copies = crate::rerun::epq::copy_row::entries(gx, others.iter().filter(|m| m.mark == RowMarkType::ROW_MARK_COPY).map(|m| m.rti));
    // or a copy entry of another write's COPY mark, a data-modifying CTE's that rechecks in its own IR beside this
    // one: its pipelines produce nothing this recheck reruns
    if write {
        copies.extend_in(beside_ir_entries(gx, k));
    }
    for m in others {
        // a flattened UNION ALL's COPY mark stores no row: PostgreSQL's recheck hands it to no scan and scans the
        // members, which no mark names, as the statement did; their producers rerun over their whole scans. A union of
        // constant arms only keeps the COPY row's own form below (its refusal, COPY_MARK)
        let member = |r: u32| members.iter().any(|e| e.0 == m.rti && e.1 == r);
        // no mark names these either, so EvalPlanQual scans them again whole: an arm the planner keeps as a Subquery
        // Scan over its relation's scan, a scan feeding an arm kept over an Append of its own (`nested_arm`), the one
        // live member a Subquery Scan keeps (`lone_member`)
        let union_arm = |q: usize| union_arm_of(gx, q, &member) || nested_arm_feed(gx, q, &member) || lone_member(gx, q, m.rti);
        let arms = (0..gx.pipelines().len()).filter(|&q| q != k && (scan_of(&gx.pipelines()[q].source).is_some_and(|(r, _)| member(r)) || union_arm(q)));
        // or that one live member is the rechecking pipeline's own scan: its site stays unsubstituted
        // (`place_rescans`)
        if one && m.mark == RowMarkType::ROW_MARK_COPY && gx.graph.copy_one.iter().any(|e| e.0 == m.rti) {
            let own = &mut px.ext_mut::<CopySites>(Face::End).2;
            if !own.contains(&k) {
                own.push_in(k);
            }
            lone = true;
            continue;
        }
        // or every feed of the union the write's own pipeline reads, whatever its members: each reruns whole, a scan's
        // position cleared, a Result made again
        if let Some(feeds) = settled.as_ref().filter(|_| m.mark == RowMarkType::ROW_MARK_COPY && gx.graph.copy_unions.iter().any(|e| e.0 == m.rti)) {
            for &q in feeds.iter() {
                if scan_of(&gx.pipelines()[q].source).is_some() {
                    let Some(s) = px.pipeline_site(q) else { crate::refuse!(node, Reason::Bug { payload: "a settled union's feed made after the rechecking pipeline" }) };
                    rescan.push_in(Rc::new(Cell::new(s))); // alloc: Program
                }
                made.push_in(q);
            }
            // a MERGE's actions and a RETURNING list read the ORIGINAL source row on the recheck (ExecMergeMatched's
            // planSlot): the mark's record is stored in a copy site of its own, held there on the recheck node and
            // read back by the end
            if merge || wd.is_some_and(|w| crate::ops::modifytable::update_built::ret_record(gx, w).is_some()) {
                out.push_in(stored_row(px, node, m));
                kin.push_in(false);
            }
            continue;
        }
        // a MERGE with NOT MATCHED BY SOURCE actions rechecks its join condition over the newest version and the
        // ORIGINAL source row, and its target is the outer side, so the members' re-joined rows decide nothing: the
        // union's record row re-joins the stored row (`copy_pos`)
        let original = merge && wd.is_some_and(|w| w.merge.as_ref().is_some_and(|mm| mm.join_cond.is_some())) && gx.graph.record_rows.iter().any(|r| r.scanrelid == m.rti);
        if m.mark == RowMarkType::ROW_MARK_COPY && arms.clone().next().is_some() && !original {
            // PostgreSQL's MERGE actions and RETURNING read the ORIGINAL plan row after EvalPlanQual, never the
            // members' re-joined one: a MERGE of WHEN MATCHED actions alone and a RETURNING list of the union's own
            // columns read the stored record; any other refuses
            if write && (merge || wd.is_some_and(|w| w.returning.is_some_and(|l| !crate::ops::modifytable::ret_cols::outer(l).is_empty()))) {
                let served = wd.is_some_and(|w| match w.merge.as_ref() {
                    Some(mm) => crate::ops::modifytable::update_built::settled_merge(gx, w, mm),
                    None => crate::ops::modifytable::update_built::ret_record(gx, w).is_some(),
                });
                if !served {
                    shape(node, REJOINED);
                }
                out.push_in(stored_row(px, node, m));
                kin.push_in(false);
                px.ext_mut::<CopySites>(Face::End).3.push_in(m.rti);
            }
            let arms: PgVec<'_, usize> = arms.collect_in(mcx);
            for &q in arms.iter() {
                let Some(s) = px.pipeline_site(q) else { crate::refuse!(node, Reason::Bug { payload: "a union member's producer made after the rechecking pipeline" }) };
                made.push_in(q);
                rescan.push_in(Rc::new(Cell::new(s))); // alloc: Program
            }
            made.extend_in(const_feeds(gx, k, &arms[..]));
            continue;
        }
        if m.mark == RowMarkType::ROW_MARK_COPY {
            let (q, pos, up) = copy_pos(px, k, node, m, write, inners, &copies);
            entry_own |= q == k;
            made.push_in(q);
            made.extend_in(up.iter().copied()); // D732-rest: never rerun (recheck_skip)
            skip.extend_in(up);
            out.push_in(pos);
            kin.push_in(false);
            continue;
        }
        if m.lock == LockKind::None && m.mark != RowMarkType::ROW_MARK_REFERENCE || m.ctid_col <= 0 {
            crate::refuse!(node, Reason::Bug { payload: "a non-target mark that neither locks nor is REFERENCE / COPY, or no ctid junk column" });
        }
        // or its TABLESAMPLE scan, the substituted row handed on without the sample filter
        let scans = |q: &usize| q != &k && (scan_of(&gx.pipelines()[*q].source).is_some_and(|(r, relid)| r == m.rti && relid == m.relid) || sample_of(&gx.pipelines()[*q].source, m));
        let Some(q) = (0..gx.pipelines().len()).find(scans) else {
            // the relation a nest inner of a de-duplicating producer scans stores no row: the recheck reruns that
            // producer with the inner scanning again under the statement's snapshot
            if let Some((pq, ik)) = crate::ops::modifytable::nest_ref::deduped_inner(gx, k, m).filter(|_| write) {
                let Some(s) = px.pipeline_site(ik) else { crate::refuse!(node, Reason::Bug { payload: "a de-duplicated producer's nest inner whose scan site is not numbered" }) };
                if !made.contains(&pq) {
                    made.push_in(pq);
                }
                rescan.push_in(Rc::new(Cell::new(s))); // alloc: Program
                continue;
            }
            match nest_scan(gx, k, m).filter(|_| inners) {
                Some(ik) => out.push_in(inner_pos(px, node, m, ik)),
                None => out.push_in(own_pos(px, k, node, m)),
            }
            kin.push_in(child(m) || kin_col(m) > 0);
            continue;
        };
        // a child another write arm scans holds no row of this arm's: PostgreSQL's fetch of it finds another tableoid
        // and gives none, and the recheck never reruns that arm
        if child(m) && arm_write(q) && arm_write(k) {
            continue;
        }
        // a child a nest inner's union arm scans keeps its row in a RowOf site of the arm's scan site, gated on the
        // family's tableoid; the recheck reopens the inner over that row or none
        if inners && write && child(m) && crate::ops::modifytable::nest_ref::family_feed(gx, k, q) {
            out.push_in(inner_pos(px, node, m, q));
            made.push_in(q);
            kin.push_in(true);
            continue;
        }
        let pq = &gx.pipelines()[q];
        if pq.desc.produces().is_none() || pq.ops.iter().any(|o| matches!(o, Op::Write(_) | Op::Lock(_))) {
            shape(node, crate::admit::refusal::READS_PRODUCT);
        }
        if sample_of(&pq.source, m) {
            fires::fire("epq.sample_ref"); // shapecheck fire signal (D3278 SAMPLE): a recheck substitutes a mark's row in a TABLESAMPLE scan
        }
        made.push_in(q);
        // a NULL ctid gives no row whichever pipeline's outer join null-extended it, a producer's LEFT join too
        out.push_in(inner_pos(px, node, m, q));
        kin.push_in(child(m) || kin_col(m) > 0);
    }
    // then the target is scanned by a producer (the build side of the join the pipeline probes, a merge join's sorted
    // outer): the recheck reruns it at the host's newest version, and after it a producer draining one it reruns; so
    // too when a write's COPY row enters on the pipeline itself, or the emit scans a union's lone member
    if out.iter().any(|p: &MarkPos| p.own) || write && (entry_own || lone) || matches!(gx.pipelines()[k].source, Source::Breaker { .. }) && gx.pipelines()[k].ops.iter().any(|o| matches!(o, Op::Write(_))) {
        made.extend_in((0..gx.pipelines().len()).filter(|q| *q != k && scan_of(&gx.pipelines()[*q].source).is_some_and(|(r, _)| target(r))));
    }
    // every other producer is one marked relation's; another emit only a sibling Append arm, which the recheck steps
    // over
    let arm = |q: usize| gx.pipelines()[q].ops.iter().any(|o| matches!(o, Op::Append(AppendDesc::Arm { .. })));
    let product = |q: usize| gx.pipelines()[q].desc.produces().is_some();
    // an InitPlan's members run once per execution: the recheck reads its value, as EvalPlanQualStart copies an
    // evaluated InitPlan's param, and never reruns them; a lock's when lock_init.rs admits each
    let init = crate::ops::lockrows::lock_init::members(px, k, node, write, init_members);
    // a SubPlan's materialized rows rerun, as EvalPlanQual runs the subplan again
    let subs: PgVec<'_, usize> = (0..gx.pipelines().len()).filter(|&q| q != k && !made.contains(&q) && !init.contains(&q) && sub_producer(gx, k, q, marks, target)).collect_in(mcx);
    if !subs.is_empty() {
        fires::fire("epq.subplan_rerun"); // shapecheck fire signal (D3278 SUBPLAN): a SubPlan's producer in the recheck's rerun set
    }
    made.extend_in(subs);
    // a producer over a Result with no child reruns at a write's recheck, as EvalPlanQual evaluates it again; only one
    // a rerun pipeline (or `k`) reads
    if write {
        let reads = |r: usize, q: usize, s: u8| gx.pipelines()[r].desc.consumes.contains(&s) && gx.life_of(r, s).is_some_and(|l| l.0 as usize == q);
        let consts: PgVec<'_, usize> = (0..gx.pipelines().len()).filter(|&q| q != k && !made.contains(&q) && !init.contains(&q) && const_producer(gx, q) && gx.pipelines()[q].desc.produces().is_some_and(|s| made.iter().copied().chain([k]).any(|r| reads(r, q, s)))).collect_in(mcx);
        if !consts.is_empty() {
            fires::fire("epq.const_build"); // shapecheck fire signal (D3418 CONST-BUILD): a recheck reruns a Result's producer
        }
        made.extend_in(consts);
    }
    // to a fixpoint, every producer whose every slot a rerun producer makes (a merge join's inner Materialize over its
    // Sort, an Agg over a marked scan); a recheck_skip producer's slot opens empty, never a rerun's input
    let made_slot = |made: &[usize], slot: u8| made.iter().any(|&m| !skip.contains(&m) && gx.pipelines()[m].desc.produces() == Some(slot));
    let reruns = |made: &[usize], q: usize| {
        let p = &gx.pipelines()[q];
        let own = |o: &Op<'_>| matches!(o, Op::Write(_) | Op::Lock(_) | Op::Join(JoinDesc::Nest { .. }));
        product(q) && matches!(p.source, Source::Breaker { .. }) && !p.ops.iter().any(own) && p.desc.consumes.iter().all(|&slot| made_slot(made, slot))
    };
    // a lock's recheck reruns a settled union's reader once it reruns every feed of the union's spool: the recheck's
    // spool is its own and empty, as EvalPlanQualStart's fresh tuplestores; a feed it skips leaves the reader out
    let lock = !write && gx.pipelines()[k].ops.iter().any(|o| matches!(o, Op::Lock(_)));
    // the pipelines filling each slot `q` reads: its union's feeds, else the slot's last producer before `q`
    let fills = |q: usize, slot: u8| match crate::rerun::union_arms::union_of(&gx.pipelines()[q]) {
        Some((s, _)) if s == slot => crate::rerun::union_join_arms::feeds(gx, q, slot),
        _ => (0..q).rev().find(|&m| gx.pipelines()[m].desc.produces() == Some(slot)).into_iter().collect(),
    };
    let feeds_made = |made: &[usize], q: usize| gx.pipelines()[q].desc.consumes.iter().all(|&slot| { let f = fills(q, slot); !f.is_empty() && f.iter().all(|m| made.contains(m) && !skip.contains(m)) });
    let union_of = |q: usize| crate::rerun::union_arms::union_reader(&gx.pipelines()[q]);
    let union_reader = |made: &[usize], q: usize| union_of(q) && feeds_made(made, q);
    while let Some(q) = (0..gx.pipelines().len()).find(|&q| (write || lock && union_reader(&made[..], q)) && q != k && !made.contains(&q) && !init.contains(&q) && reruns(&made[..], q)) {
        made.push_in(q);
    }
    // the planner's dummy relation never emits a row: nothing to rerun
    let dummy = |q: usize| crate::ops::shared::dummy::dummy(gx, q, gx.pipelines()[q].ops.len());
    // the members of a rerun set whose SubPlan only the MERGE's actions read are stepped past by the recheck and rerun
    // by the action at its read, over the recheck node with the newest version's arguments
    let pk = &gx.pipelines()[k];
    let wk = pk.ops.iter().find_map(|o| if let Op::Write(w) = o { Some(w) } else { None });
    // or one only the write's RETURNING list reads, a step after the write: rerun per returned row
    let ret = |i: usize, o: &Op<'_>, w: &gravity_decompose::ops::shared::modifytable::WriteDesc<'_>| match o {
        Op::SubPlan(d) if pk.ops[..i].iter().any(|o| matches!(o, Op::Write(_))) && crate::ops::modifytable::returning::ret_only_sub(w, d.plan_id) => Some(d.plan_id),
        _ => None,
    };
    // or a SubPlan step a MERGE chain's join qual reads: the rerun of the chain's probe reads it over the new pair
    let qual = |o: &Op<'_>, w: &gravity_decompose::ops::shared::modifytable::WriteDesc<'_>| match o {
        Op::SubPlan(d) if w.merge.is_some() && join_qual_sub(o) => Some(d.plan_id),
        _ => None,
    };
    let acts: PgVec<'_, i32> = wk.map_or_else(|| PgVec::new_in(mcx), |w| pk.ops.iter().enumerate().filter_map(|(i, o)| if crate::ops::modifytable::merge::admit::action_sub(o, w) { crate::graph::lazy_nested_sub(o) } else { ret(i, o, w).or_else(|| qual(o, w)) }).collect_in(mcx));
    let act_rerun = |q: usize| gx.graph.reruns.iter().any(|r| acts.contains(&r.plan_id) && r.pipelines.iter().any(|&m| usize::from(m) == q));
    // or a pulled CTE only those action SubPlans read
    let act_cte = act_ctes(gx, k, wk, &act_rerun);
    let act_set = |q: usize| act_rerun(q) || act_cte.contains(&q);
    // the set of a check option's hashed SubPlan only the write's host-fed probe reads
    let wco = wco_sets(gx, k);
    // the lock's own pipeline over a settled union reads every feed's rows
    let lock_union = lock && union_of(k) && !feeds_made(&made[..], k);
    let drained = drained(gx);
    if !drained.is_empty() {
        fires::fire("epq.drained_cte"); // shapecheck fire signal (D3278 DRAINED): a recheck beside an unread writing CTE's pipelines
    }
    // a correlated SubPlan's rerun set whose step a rerun producer holds: a lock's, or a moving UPDATE's
    let moving = write && wd.is_some_and(moves);
    // or the SubPlan steps before a write's nest, or any `runner_write`'s
    let nested = write && !moving && wd.is_some_and(|w| crate::ops::modifytable::nest_write::dml_form(gx, k, w).is_some());
    let subset = if lock { sub_sets(gx, k, &made[..], &skip[..]) } else if moving || nested || write && runner_write(gx, k) { move_sets(gx, k, &made[..], &skip[..]) } else { PgVec::new_in(mcx) };
    // or the set a hashed SubPlan step there probes, rebuilt or probed as built
    let hashed = if lock { hashed_sets(gx, k, &made[..], &skip[..]) } else if write { kept_sets(gx, k, &made[..], &skip[..]) } else { PgVec::new_in(mcx) };
    if subset.iter().any(|q| !made.contains(q) && !init.contains(q)) {
        fires::fire("epq.sub_set"); // shapecheck fire signal (D3379 SUBSET): a lock's recheck reruns a producer's SubPlan step over its set
    }
    // the post pipelines run after the emit
    let after = gx.after_emit();
    if lock_union || (0..gx.pipelines().len()).any(|q| q != k && !init.contains(&q) && !dummy(q) && !act_set(q) && !wco.contains(&q) && !after.contains(&q) && !subset.contains(&q) && !hashed.contains(&q) && if product(q) { !made.contains(&q) } else { !arm(q) }) {
        shape(node, crate::admit::refusal::READS_PRODUCT);
    }
    // PostgreSQL keeps hj_OuterNotEmpty across rechecks: `epq_first` names that probe's build to the driver
    epq_first(px, k, &made[..], &skip[..]);
    // a gated position's column is its own mark's family tableoid{rowmarkId} (the mark at the position's relation and
    // ctid column: a self-joined tree's two families differ in that column), else the write family's
    let toid = |i: usize| out.get(i).and_then(|p| marks.iter().find(|m| !m.parent && m.relid == p.relid && m.ctid_col == p.col)).map_or(0, |m| m.toid_col.max(0));
    let cols: PgVec<'_, i16> = kin.iter().enumerate().map(|(i, &g)| if !g { 0 } else if toid(i) > 0 { toid(i) } else if families.len() == 1 { families[0].1 } else { 0 }).collect_in(mcx);
    let gate = match cols.iter().any(|&c| c > 0) {
        true => {
            let Some(of) = typefacts::facts_of(gx.facts, types_core::catalog::OIDOID) else { crate::refuse!(node, Reason::Bug { payload: "the oid type the catalog does not know" }) };
            Some((of, cols))
        }
        false => None,
    };
    Marks { pos: out, tid: Some(tid), gate, rescan }
}

/// A union COPY mark's record in a copy site of its own (made once per mark), held there on the recheck node for the
/// readers of the ORIGINAL row.
fn stored_row(px: &mut Px<'_, '_>, node: i32, m: &RowMark) -> MarkPos {
    let made_site = px.ext::<CopySites>(Face::End).and_then(|c| c.0.iter().find(|e| e.0 == m.rti)).map(|e| e.1.clone());
    let site = made_site.unwrap_or_else(|| {
        let site = px.add_late_site(SiteDesc::copy(px.arena, m.rti));
        px.ext_mut::<CopySites>(Face::End).0.push_in((m.rti, site.clone()));
        site
    });
    let Some(tf) = typefacts::facts_of(px.gx.facts, RECORDOID) else { crate::refuse!(node, Reason::Bug { payload: "the record type the catalog does not know" }) };
    if m.ctid_col <= 0 {
        crate::refuse!(node, Reason::Bug { payload: "a settled union's COPY mark without its wholerow junk column" });
    }
    MarkPos { site, relid: 0, col: m.ctid_col, copy: Some(tf), own: false, null_empty: false, of: None }
}

/// Pipeline `q` is an arm of the same Append as a pipeline scanning a member relation of the mark, both of
/// `arm_node`'s shape.
fn union_arm_of(gx: &Gx<'_, '_>, q: usize, member: &dyn Fn(u32) -> bool) -> bool {
    let ps = gx.pipelines();
    let Some(n) = arm_node(&ps[q]) else { return false };
    (0..ps.len()).any(|x| x != q && scan_of(&ps[x].source).is_some_and(|(r, _)| member(r)) && arm_node(&ps[x]) == Some(n))
}

/// The constant feeds (a Result with no child, under filters and projections) of the unions member pipelines `arms`
/// feed: EvalPlanQual makes their rows again.
fn const_feeds<'g>(gx: &Gx<'g, '_>, k: usize, arms: &[usize]) -> PgVec<'g, usize> {
    use crate::rerun::union_arms::feed_of;
    let ps = gx.pipelines();
    let slots: PgVec<'_, u8> = arms.iter().filter_map(|&q| feed_of(&ps[q])).collect_in(gx.mcx);
    let simple = |q: usize| ps[q].ops.split_last().is_some_and(|(last, body)| !matches!(last, Op::Filter(_) | Op::Project(_)) && body.iter().all(|o| matches!(o, Op::Filter(_) | Op::Project(_))));
    let fed = |q: usize| feed_of(&ps[q]).is_some_and(|s| slots.contains(&s));
    (0..ps.len()).filter(|&q| q != k && !arms.contains(&q) && matches!(ps[q].source, Source::Const { .. }) && ps[q].desc.consumes.is_empty() && fed(q) && simple(q)).collect_in(gx.mcx)
}

/// Pipeline `q` scans the one live member of the flattened UNION ALL of COPY mark `rti` (no Append carries the mark)
/// under filters and projections up to that member's Subquery Scan.
fn lone_member(gx: &Gx<'_, '_>, q: usize, rti: u32) -> bool {
    let p = &gx.pipelines()[q];
    let scan = matches!(p.source, Source::Range { am: Am::Heap, .. } | Source::Index { am: Am::Heap, only: false, .. } | Source::Bitmap { am: Am::Heap, .. });
    let at = |node: i32| p.node_ops.iter().find(|n| n.node_id == node).map(|n| usize::from(n.first_op));
    let quiet = |j: usize| p.ops.iter().take(j).all(|o| matches!(o, Op::Filter(_) | Op::Gate(_) | Op::Project(_)));
    scan && gx.graph.copy_one.iter().any(|e| e.0 == rti && at(e.1).is_some_and(quiet))
}

/// Pipeline `q` feeds the settled union of an arm PostgreSQL keeps as a Subquery Scan over an Append of its own, that
/// arm a feed of the union a member relation's scan feeds too.
fn nested_arm_feed(gx: &Gx<'_, '_>, q: usize, member: &dyn Fn(u32) -> bool) -> bool {
    use crate::rerun::union_arms::{feed_of, union_of};
    let ps = gx.pipelines();
    let Some(v) = feed_of(&ps[q]) else { return false };
    let Some(e) = (q + 1..ps.len()).find(|&x| union_of(&ps[x]).is_some_and(|u| u.0 == v)) else { return false };
    let Some(u) = feed_of(&ps[e]) else { return false };
    let scans_member = |x: usize| x != q && scan_of(&ps[x].source).is_some_and(|(r, _)| member(r)) && feed_of(&ps[x]) == Some(u);
    crate::ops::modifytable::update_built::nested_arm(gx, e, u).is_some_and(|f| f.contains(&q)) && (0..ps.len()).any(scans_member)
}

/// The plan node of the Append whose arm pipeline `p` is: a heap range or index scan under filters and projections,
/// its one arm op, then the op that hands its rows on, reading no other product.
fn arm_node(p: &gravity_decompose::PipelineNode<'_>) -> Option<i32> {
    let scan = matches!(p.source, Source::Range { am: Am::Heap, .. } | Source::Index { am: Am::Heap, only: false, .. });
    let (last, body) = p.ops.split_last()?;
    let mut arm = body.iter().enumerate().filter(|(_, o)| crate::graph::is_arm(o));
    let (Some((j, _)), None) = (arm.next(), arm.next()) else { return None };
    let quiet = body.iter().all(|o| matches!(o, Op::Filter(_) | Op::Project(_)) || crate::graph::is_arm(o));
    let hands = matches!(last, Op::Sort(_) | Op::Append(AppendDesc::Feed { .. }));
    (scan && quiet && hands && p.desc.consumes.is_empty()).then(|| crate::rerun::inner::op_node(p, j))
}

/// A Result with no child under filters, gates and projections, ending in its last op's breaker: it reads no relation
/// and no other product, so its rerun makes the rows the run made.
pub(crate) fn const_producer(gx: &Gx<'_, '_>, q: usize) -> bool {
    let p = &gx.pipelines()[q];
    let quiet = |o: &Op<'_>| matches!(o, Op::Filter(_) | Op::Gate(_) | Op::Project(_));
    matches!(p.source, Source::Const { .. }) && p.desc.consumes.is_empty() && p.ops.split_last().is_some_and(|(l, before)| matches!(l, Op::Join(JoinDesc::Build { .. })) && before.iter().all(quiet))
}

/// Marks the build that pipeline `k`'s `epq_probe` reads, when the recheck reruns it, `BUILDSIDE_EPQ_FIRST`, with the
/// probe's frame word (`EPQ_WORD`). ExecReScanHashJoin keeps `hj_OuterNotEmpty` across one statement's rechecks: once
/// a recheck's outer side reached the join, later ones build first and, over an empty build, never run the outer side
/// (its VOLATILE calls, its errors). The driver's `Entry::rerun` reads the word after each called recheck and skips
/// the stopped call over an empty build while it is set.
fn epq_first(px: &mut Px<'_, '_>, k: usize, made: &[usize], skip: &[usize]) {
    let gx = px.gx;
    let Some(j) = epq_probe(gx, k) else { return };
    let Some(Op::Join(JoinDesc::Probe { slot, .. })) = gx.pipelines()[k].ops.get(j) else { return };
    let Some(b) = gx.life_of(k, *slot).map(|l| l.0 as usize).filter(|b| made.contains(b) && !skip.contains(b)) else { return };
    let word = u64::from(px.frame_word(WordKey::Open { face: Face::Join, k, j: crate::frame::px::key_j(j), i: EPQ_WORD })) + 1;
    let id = px.ident(b) as u16;
    let ours = |p: &gravity_program::protos::Proto| p.kind == gravity_program::protos::ProtoKind::BuildSide && p.pipeline == id && p.peer as usize == k && p.read[0].is_some();
    let arg = gravity_program::protos::BUILDSIDE_EPQ_FIRST | word << gravity_program::protos::BUILDSIDE_EPQ_WORD_SHIFT;
    px.protos.iter_mut().filter(|p| ours(p)).for_each(|p| p.arg |= arg);
}

/// The probe's open-word index (`WordKey::Open`, `Face::Join`) of its `hj_OuterNotEmpty` record.
pub(crate) const EPQ_WORD: u8 = 6;

/// Build `b` of probe `j` of pipeline `k` holds its error for the probe's first row and takes no lazy road over a
/// recursive union (`endless`).
pub(crate) fn held_build(gx: &Gx<'_, '_>, b: usize, k: usize, j: usize) -> bool {
    !crate::ops::hashjoin::build_class::endless(gx, b, k) && crate::ops::hashjoin::build_class::defers(gx, b, k, j)
}

/// The probe whose `hj_OuterNotEmpty` a recheck reads: the last one of a writing or locking pipeline `k`, an
/// outer-first INNER or SEMI hash join. Only the topmost join: its build-first call over an empty build returns before
/// anything below it runs, and no join above it resets a flag PostgreSQL would read.
pub(crate) fn epq_probe(gx: &Gx<'_, '_>, k: usize) -> Option<usize> {
    if k >= gx.pipelines().len() {
        return None;
    }
    let p = &gx.pipelines()[k];
    if !p.ops.iter().any(|o| matches!(o, Op::Write(_) | Op::Lock(_))) {
        return None;
    }
    let j = p.ops.iter().rposition(|o| matches!(o, Op::Join(JoinDesc::Probe { .. })))?;
    matches!(&p.ops[j], Op::Join(JoinDesc::Probe { outer_first: true, jointype: JoinType::JOIN_INNER | JoinType::JOIN_SEMI, catalog: false, .. })).then_some(j)
}

/// The pipeline of each pulled CTE (a plan of one pipeline) that only a MERGE action's lazily lent SubPlan reads.
/// EvalPlanQualStart copies the parent's param values, so the recheck's CteScan reads the statement's one tuplestore,
/// never the CTE run again: the recheck steps past that plan, and the action's re-lend reads the statement's store
/// through the CTE's object.
fn act_ctes<'g>(gx: &Gx<'g, '_>, k: usize, w: Option<&gravity_decompose::ops::shared::modifytable::WriteDesc<'_>>, act: &dyn Fn(usize) -> bool) -> PgVec<'g, usize> {
    let Some(w) = w.filter(|w| w.cmd == gravity_program::Cmd::Merge) else { return PgVec::new_in(gx.mcx) };
    let ps = gx.pipelines();
    let n = ps.len();
    let inners = ps.inners();
    // the op of pipeline `k` embedded inner `i` lies under (through its nesting), if `k` is its top owner
    let top = |mut i: usize| loop {
        let (o, j) = inners[i].0;
        if o < n {
            return (o == k).then_some(j);
        }
        i = o - n;
    };
    let read = |x: &gravity_decompose::PipelineNode<'_>, slot: u8| matches!(x.source, Source::Breaker { slot: s } if s == slot);
    let lent = |slot: u8| !read(&ps[k], slot) && inners.iter().enumerate().filter(|(_, x)| read(x.1, slot)).all(|(i, _)| top(i).is_some_and(|j| crate::ops::modifytable::merge::admit::action_sub(&ps[k].ops[j], w)));
    let descs: PgVec<'_, gravity_program::Pipeline> = ps.iter().map(|p| p.desc.clone()).collect_in(gx.mcx);
    let d = &descs[..];
    let readers = |c: usize| (0..n).filter(|&q| q != c && gravity_program::lives::reads(d, q, gravity_program::LifeId(c as u16))).collect_in(gx.mcx);
    let ctes = gx.graph.init_plans.iter().filter(|i| matches!(i.link, gravity_decompose::ops::shared::subplan::SubLink::Cte)).map(|i| i.pipeline as usize);
    ctes.filter(|&c| c < n && c != k && ps[c].desc.consumes.is_empty() && ps[c].desc.produces().is_some_and(lent)).filter(|&c| {
        let r = readers(c);
        !r.is_empty() && r.iter().all(|&q| q == k || act(q))
    })
    .collect_in(gx.mcx)
}

/// The pipelines of every data-modifying CTE no pipeline reads, and to a fixpoint every producer only those read:
/// PostgreSQL's EvalPlanQual tree holds no CteScan of such a CTE, so a recheck neither reruns nor reads them
/// (`Pipeline::recheck_skip`). A slot another life reuses counts as read (fail closed). Only a CTE whose every write
/// has a RETURNING list: one without stores nothing, so nothing drains it (post.rs runs it).
pub fn drained(gx: &Gx<'_, '_>) -> Vec<usize> {
    let ps = gx.pipelines();
    let n = ps.len();
    let readers = |q: usize| ps[q].desc.produces().map_or_else(|| PgVec::new_in(gx.mcx), |s| (0..n).filter(|&m| m != q && ps[m].desc.consumes.contains(&s)).collect_in(gx.mcx));
    let writes = |c: usize| ps[c].ops.iter().any(|o| matches!(o, Op::Write(w) if w.cmd != gravity_program::Cmd::Select));
    let stored = |c: usize| ps[c].ops.iter().all(|o| !matches!(o, Op::Write(w) if w.cmd != gravity_program::Cmd::Select && w.returning.is_none()));
    let mut set: Vec<usize> = (0..n).filter(|&c| gx.cte_write(c) && writes(c) && stored(c) && ps[c].desc.produces().is_some() && readers(c).is_empty()).collect(); // alloc: Program
    if set.is_empty() {
        return set;
    }
    while let Some(q) = (0..n).find(|&q| !set.contains(&q) && { let r = readers(q); !r.is_empty() && r.iter().all(|x| set.contains(x)) }) {
        set.push(q); // alloc: Program
    }
    set
}

/// The members of every correlated SubPlan's rerun set whose step lies in the stopped pipeline `k` or in a producer
/// the recheck reruns, to a fixpoint through the members' own steps. The recheck steps past them and the step reruns
/// its set on the recheck node over the newest version's arguments, its scans unsubstituted, as EvalPlanQual
/// re-evaluates the SubPlan in its plan copy.
fn sub_sets<'g>(gx: &Gx<'g, '_>, k: usize, made: &[usize], skip: &[usize]) -> PgVec<'g, usize> {
    let ps = gx.pipelines();
    let mut runs: PgVec<'_, usize> = made.iter().copied().filter(|q| !skip.contains(q)).chain([k]).collect_in(gx.mcx);
    let mut out: PgVec<'_, usize> = PgVec::new_in(gx.mcx);
    loop {
        let inners = ps.inners();
        let plans: PgVec<'_, i32> = runs.iter().flat_map(|&q| ps[q].ops.iter()).chain(inners.iter().filter(|x| runs.contains(&x.0 .0)).flat_map(|x| x.1.ops.iter())).filter_map(|o| if let Op::SubPlan(d) = o { Some(d.plan_id) } else { None }).collect_in(gx.mcx);
        let mut more: PgVec<'_, usize> = gx.graph.reruns.iter().filter(|r| r.plan_id != 0 && plans.contains(&r.plan_id)).flat_map(|r| r.pipelines.iter().map(|&m| usize::from(m))).filter(|m| *m != k && !out.contains(m)).collect_in(gx.mcx);
        more.sort_unstable();
        more.dedup();
        if more.is_empty() { return out }
        out.extend_in(more.iter().copied());
        runs = more;
    }
}

/// A SET of a partition key: its EvalPlanQual is ExecCrossPartitionUpdate's, so rowop_epq.rs `subs_form` keeps the
/// runner's recheck.
fn moves(w: &gravity_decompose::ops::shared::modifytable::WriteDesc<'_>) -> bool {
    use gravity_decompose::ops::shared::modifytable::Member;
    w.cmd == gravity_program::Cmd::Update && w.merge.is_none() && (w.members.has(Member::CrossPartition) || w.route.is_some_and(|r| r.cross_partition))
}

/// `sub_sets` for a moving UPDATE's pipeline `k`, the steps of its sibling arms counted too: `k`'s steps rerun their
/// sets over the newest version, a qual's as EvalPlanQual does and a check option's as over the row the recheck made;
/// a sibling arm's are never run there. None when a member is one a set keeps from its first run: the recheck node
/// never made that run.
fn move_sets<'g>(gx: &Gx<'g, '_>, k: usize, made: &[usize], skip: &[usize]) -> PgVec<'g, usize> {
    let ps = gx.pipelines();
    let sibling = |q: usize| q != k && ps[q].ops.iter().any(|o| matches!(o, Op::Append(AppendDesc::Arm { .. }))) && ps[q].ops.iter().any(|o| matches!(o, Op::Write(_)));
    let runs: PgVec<'_, usize> = made.iter().copied().chain((0..ps.len()).filter(|&q| sibling(q))).collect_in(gx.mcx);
    let sets = sub_sets(gx, k, &runs[..], skip);
    if sets.iter().any(|&q| gx.graph.kept.iter().any(|&m| usize::from(m) == q)) {
        return PgVec::new_in(gx.mcx);
    }
    sets
}

/// The pipelines that build the sets the hashed SubPlan steps of the stopped pipeline `k` or of a rerun producer probe
/// (a job queue's claim: `.. WHERE active AND (nextcall <= now() OR EXISTS (..)) FOR NO KEY UPDATE SKIP LOCKED`), and
/// to a fixpoint a product only those read; none when one of them writes or locks. PostgreSQL builds the hash table
/// again in its recheck state under the statement's snapshot, over the rows the statement's set holds. The recheck
/// steps past these builds (a rebuild over the sealed set would insert into it), and the probe reads the set as built,
/// or builds it there at its first probe.
fn hashed_sets<'g>(gx: &Gx<'g, '_>, k: usize, made: &[usize], skip: &[usize]) -> PgVec<'g, usize> {
    use gravity_decompose::ops::shared::subplan::SubForm;
    let ps = gx.pipelines();
    let runs = made.iter().copied().filter(|q| !skip.contains(q)).chain([k]);
    // the nearest producer of its slot before the probing pipeline
    let mut out: PgVec<'_, usize> = PgVec::new_in(gx.mcx);
    for r in runs {
        for o in ps[r].ops.iter() {
            let Op::SubPlan(d) = o else { continue };
            let SubForm::Hashed { slot } = d.form else { continue };
            match (0..r).rev().find(|&q| ps[q].desc.produces() == Some(slot)) {
                Some(q) if !out.contains(&q) => out.push_in(q),
                Some(_) => {}
                None => return PgVec::new_in(gx.mcx),
            }
        }
    }
    // (a join inside the set's subquery)
    let only = |out: &[usize], q: usize| ps[q].desc.produces().is_some_and(|s| {
        let mut readers = (0..ps.len()).filter(|&r| ps[r].desc.consumes.contains(&s)).peekable();
        readers.peek().is_some() && readers.all(|r| out.contains(&r))
    });
    while let Some(q) = (0..ps.len()).find(|&q| q != k && !out.contains(&q) && only(&out[..], q)) {
        out.push_in(q);
    }
    let acts = |q: &usize| ps[*q].ops.iter().any(|o| matches!(o, Op::Write(_) | Op::Lock(_)));
    if out.iter().any(acts) || super::inits::late_over_cte(gx, &out[..]) {
        return PgVec::new_in(gx.mcx);
    }
    out
}

/// `hashed_sets` for the write of pipeline `k` the runner rechecks (`DELETE .. WHERE a IN (..) AND b NOT IN (..)`),
/// when no set's plan acts: a VOLATILE call or a lock runs again in PostgreSQL's rebuild; else none.
fn kept_sets<'g>(gx: &Gx<'g, '_>, k: usize, made: &[usize], skip: &[usize]) -> PgVec<'g, usize> {
    use gravity_decompose::ops::shared::subplan::SubForm;
    let ps = gx.pipelines();
    let lazy = |q: &usize| matches!(ps[*q].ops.last(), Some(Op::SubPlan(d)) if matches!(d.form, SubForm::Build) && crate::ops::subplan::hashed::lazy_build(d));
    let sets = hashed_sets(gx, k, made, skip);
    if !runner_write(gx, k) || sets.iter().any(lazy) {
        return PgVec::new_in(gx.mcx);
    }
    sets
}

/// Pipeline `k` holds the statement's UPDATE / DELETE, rechecked by the runner, not in the IR.
fn runner_write(gx: &Gx<'_, '_>, k: usize) -> bool {
    let p = &gx.pipelines()[k];
    p.desc.produces().is_none() && p.ops.iter().any(|o| matches!(o, Op::Write(w) if matches!(w.cmd, gravity_program::Cmd::Update | gravity_program::Cmd::Delete))) && !crate::ops::modifytable::rowop_epq::in_ir(gx, k)
}

/// Whether pipeline `q` builds a set the recheck of a lock or write after it probes: never rerun, its probe reading
/// the statement's set object.
pub fn hashed_skipped(gx: &Gx<'_, '_>, q: usize) -> bool {
    let ps = gx.pipelines();
    let lock = |k: usize| ps[k].ops.iter().any(|o| matches!(o, Op::Lock(_))) && !ps[k].ops.iter().any(|o| matches!(o, Op::Write(_))) || runner_write(gx, k);
    // in the graph's lowering a `q` after the last locking pipeline answers at once: walking every later pipeline for
    // each `q` is quadratic in an Append's arms
    let key = crate::memo::key_of(&gx.graph.pipelines);
    let last = crate::memo::read(key, |m| m.last_lock).map(|x| {
        x.unwrap_or_else(|| {
            let last = (0..ps.len()).rev().find(|&k| lock(k)).map(|k| k as u32);
            crate::memo::write(key, |m| m.last_lock = Some(last));
            last
        })
    });
    if last.is_some_and(|l| l.is_none_or(|l| l as usize <= q)) {
        return false;
    }
    let sets = |k: usize| if runner_write(gx, k) { kept_sets(gx, k, &(0..k).collect_in(gx.mcx)[..], &[]) } else { hashed_sets(gx, k, &(0..k).collect_in(gx.mcx)[..], &[]) };
    (q + 1..ps.len()).any(|k| lock(k) && sets(k).contains(&q))
}

/// Pipeline `q` materializes the rows of a SubPlan only the rechecking pipeline `k` reads, through a nested SubPlan op
/// of its own (a Materialize under an uncorrelated subquery), from a source no row mark names, reading no other
/// product. EvalPlanQual initializes every SubPlan again without EXEC_FLAG_REWIND, so each evaluation runs the subplan
/// again: one run per recheck of a row that reaches the op once. When the subplan's rows can differ or it calls a
/// VOLATILE function (`invariant` false: a nextval counts the runs), the op has to be reached by every rechecked row:
/// unconditional, only projections and other SubPlan ops before it, and `k`'s source the recheck's one test row.
fn sub_producer(gx: &Gx<'_, '_>, k: usize, q: usize, marks: &[RowMark], target: &dyn Fn(u32) -> bool) -> bool {
    use gravity_decompose::ops::shared::subplan::{SubForm, SubPlanDesc};
    let ps = gx.pipelines();
    let p = &ps[q];
    let Some(s) = p.desc.produces() else { return false };
    let marked = |rti: u32| marks.iter().any(|m| m.rti == rti);
    let source = match &p.source {
        Source::Range { scanrelid, .. } | Source::Index { scanrelid, .. } | Source::Bitmap { scanrelid, .. } => !marked(u32::from(*scanrelid)),
        Source::Const | Source::Values { .. } => true,
        _ => false,
    };
    // `k`'s descriptor lists the slots its inners read too: it may read `s` only through them
    let at_k = matches!(ps[k].source, Source::Breaker { slot } if slot == s)
        || ps[k].ops.iter().any(|o| matches!(o, Op::Join(JoinDesc::Probe { slot, .. } | JoinDesc::Merge { slot, .. }) | Op::SubPlan(SubPlanDesc { form: SubForm::Hashed { slot }, .. }) if *slot == s));
    if !source || at_k || !p.desc.consumes.is_empty() || p.ops.iter().any(|o| matches!(o, Op::Write(_) | Op::Lock(_))) || (0..ps.len()).any(|m| m != q && m != k && ps[m].desc.consumes.contains(&s)) {
        return false;
    }
    let own = scan_of(&ps[k].source).is_some_and(|(r, _)| marked(r) || target(r));
    let ops = &ps[k].ops;
    // a pulled fill runs nothing on the rerun; the reader pulls only when the test row reaches the op, so a filter
    // before it may drop the row first, as PostgreSQL's qual does
    let pulled = crate::pipes::spool_pull(gx, q).is_ok();
    let before = |o: &Op<'_>| matches!(o, Op::Project(_) | Op::SubPlan(_)) || pulled && matches!(o, Op::Filter(_) | Op::Gate(_));
    let reached = |j: usize, d: &SubPlanDesc<'_>| d.invariant || own && !d.conditional && ops[..j].iter().all(before);
    let direct = |x: &(usize, usize)| x.0 == k && matches!(&ops[x.1], Op::SubPlan(d @ SubPlanDesc { form: SubForm::Nested { .. }, .. }) if reached(x.1, d));
    let readers: PgVec<'_, (usize, usize)> = ps.inners().into_iter().filter(|x| x.1.desc.consumes.contains(&s)).map(|x| x.0).collect_in(gx.mcx);
    !readers.is_empty() && readers.iter().all(direct)
}

/// The pipelines of every InitPlan's on-demand run (its pipeline and exclusive producers), which the recheck never
/// reruns.
pub(crate) fn init_members<'g>(px: &Px<'g, '_>) -> PgVec<'g, usize> {
    let gx = px.gx;
    let descs: PgVec<'_, gravity_program::Pipeline> = gx.pipelines().iter().map(|p| p.desc.clone()).collect_in(gx.mcx);
    let inits = gx.graph.init_plans.iter().filter(|i| !matches!(i.link, gravity_decompose::ops::shared::subplan::SubLink::Cte));
    let mut set: PgVec<'g, usize> = inits.flat_map(|i| gravity_program::protos::members_in(&descs[..], &px.protos, i.pipeline as usize).members).map(usize::from).collect_in(gx.mcx);
    // a pulled CTE that only those members read is the Init's too (no Init's closure holds it: its readers pull it);
    // to a fixpoint
    let ctes = || gx.graph.init_plans.iter().filter(|i| matches!(i.link, gravity_decompose::ops::shared::subplan::SubLink::Cte)).map(|i| i.pipeline as usize);
    let d = &descs[..];
    let readers = move |c: usize| (0..d.len()).filter(move |&q| q != c && gravity_program::lives::reads(d, q, gravity_program::LifeId(c as u16)));
    while let Some(c) = ctes().find(|&c| !set.contains(&c) && readers(c).next().is_some() && readers(c).all(|q| set.contains(&q))) {
        let more: PgVec<'_, usize> = gravity_program::protos::members_in(&descs[..], &px.protos, c).members.into_iter().map(usize::from).filter(|q| !set.contains(q)).collect_in(gx.mcx);
        set.extend_in(more);
    }
    set
}

/// A COPY mark's producer and its copy site: a VALUES scan; a subquery's SubqueryScan with its copy entry, the
/// producers only the part below it reads never rerun; a function row's FROM step; last, a write's nest inner whose
/// SubqueryScan it is (`nest_copy`), whose re-open takes that row. A CTE row, and a function row with a composite
/// member, refuse by name.
fn copy_pos<'g>(px: &mut Px<'g, '_>, k: usize, node: i32, m: &RowMark, write: bool, inners: bool, beside: &[(usize, usize)]) -> (usize, MarkPos, PgVec<'g, usize>) {
    let gx = px.gx;
    let values = |q: &usize| q != &k && own_values(gx, *q, m.rti);
    let rec = gx.graph.record_rows.iter().find(|r| r.scanrelid == m.rti);
    let subquery = |q: &usize| rec.is_some_and(|r| crate::rerun::epq::copy_row::boundary(gx, *q, r).is_some());
    // last, the rechecking pipeline's own VALUES scan
    let mine = own_values(gx, k, m.rti);
    // or a lock's COPY row whose Subquery Scan a producer's nest inner runs
    let nested = || if inners && write { nest_copy(gx, k, m) } else if inners { lock_values(gx, k, m).or_else(|| lock_copy(gx, k, m)).or_else(|| producer_copy(gx, k, m)) } else { None };
    let Some(q) = (0..gx.pipelines().len()).find(values).or_else(|| (0..gx.pipelines().len()).find(subquery)).or_else(nested).or(mine.then_some(k)) else { copy_kind(gx, node, m.rti) };
    let at = rec.filter(|_| !values(&q)).and_then(|r| crate::rerun::epq::copy_row::boundary(gx, q, r)).unwrap_or(0);
    let up = crate::rerun::epq::copy_row::upstream(gx, q, at);
    let pq = &gx.pipelines()[q];
    // the copy entry on the rechecking pipeline itself: the recheck reruns k from its entry over the stored row, never
    // the part below it, a lock there (the subquery's own LockRows) included; a producer's must make its product
    let own = q == k && gx.pipelines()[k].ops.iter().take(at).all(|o| !matches!(o, Op::Write(_) | Op::Lock(_)));
    let acts = pq.ops.iter().any(|o| matches!(o, Op::Write(_))) || pq.ops.iter().skip(at).any(|o| matches!(o, Op::Lock(_)));
    let inner = q >= gx.pipelines().len();
    if !own && !inner && (q == k || pq.desc.produces().is_none() || acts) || m.ctid_col <= 0 {
        shape(node, crate::admit::refusal::READS_PRODUCT);
    }
    // a write's InitPlan members read the never-rerun part too (a MATERIALIZED CTE both scan): the recheck never
    // reruns them, and an on-demand run reads the execution's products, so they are no reader here
    let quiet: PgVec<'_, usize> = if write { up.iter().copied().chain(init_members(px)).collect_in(gx.mcx) } else { mcx::to_vec_in(&up[..], gx.mcx) };
    // a nest inner's slots are its owner's consumes too, so an owner (`k`, or a producer the recheck reruns) reading
    // them only through the inner `q` is no reader past the entry
    let owner = if inner { gx.pipelines().inners()[q - gx.pipelines().len()].0 .0 } else { k };
    let through = inner && only_through(gx, owner, q, &quiet[..]);
    if up.contains(&k) || crate::rerun::epq::copy_row::read_elsewhere(gx, q, at, &quiet[..], beside) && !through {
        shape(node, crate::admit::refusal::READS_PRODUCT);
    }
    if crate::rerun::epq::copy_row::read_elsewhere(gx, q, at, &quiet[..], &[]) && !through {
        fires::fire("epq.copy_twice"); // shapecheck fire signal (D3278 CTE TWICE): another copy entry reads this mark's producers below its boundary
    }
    // made here, before its source (copy_row::entry and values/lower.rs reuse it there)
    if own && px.ext::<CopySites>(Face::End).is_none_or(|c| c.0.iter().all(|e| e.0 != m.rti)) {
        if mine {
            let site = px.add_late_site(SiteDesc::copy(px.arena, m.rti));
            px.ext_mut::<CopySites>(Face::End).0.push_in((m.rti, site));
        } else if crate::rerun::epq::copy_row::entry(px, k).is_none() {
            shape(node, crate::admit::refusal::READS_PRODUCT);
        }
    }
    // a nest inner's scan may be made after the end: its copy site is made here, and reused then
    if inner && px.ext::<CopySites>(Face::End).is_none_or(|c| c.0.iter().all(|e| e.0 != m.rti)) {
        let site = px.add_late_site(SiteDesc::copy(px.arena, m.rti));
        px.ext_mut::<CopySites>(Face::End).0.push_in((m.rti, site));
    }
    let copy = px.ext::<CopySites>(Face::End).and_then(|c| c.0.iter().find(|e| e.0 == m.rti)).map(|e| e.1.clone());
    let Some(site) = copy else { crate::refuse!(node, Reason::Bug { payload: "a COPY mark's scan made without its copy site" }) };
    let Some(tf) = typefacts::facts_of(gx.facts, RECORDOID) else { crate::refuse!(node, Reason::Bug { payload: "the record type the catalog does not know" }) };
    (q, MarkPos { site, relid: 0, col: m.ctid_col, copy: Some(tf), own: false, null_empty: false, of: None }, up)
}

/// The copy entries of the COPY marks of every data-modifying CTE's UPDATE / DELETE other than `k`'s that rechecks in
/// its own IR.
fn beside_ir_entries<'g>(gx: &Gx<'g, '_>, k: usize) -> PgVec<'g, (usize, usize)> {
    let ps = gx.pipelines();
    let write = |c: usize| ps[c].ops.iter().find_map(|o| if let Op::Write(w) = o { Some(w) } else { None });
    let ctes = (0..ps.len()).filter(|&c| c != k && crate::ops::modifytable::rowop_epq::cte_in_ir(gx, c));
    let rtis = ctes.filter_map(write).flat_map(|w| w.mark_descs.iter().filter(|m| m.mark == RowMarkType::ROW_MARK_COPY).map(|m| m.rti));
    let mut out = crate::rerun::epq::copy_row::entries(gx, rtis.into_iter());
    // or a CTE write's COPY row entering its nest's inner: the pipeline reads the store through that nest op
    out.extend_in((0..ps.len()).filter(|&c| c != k).filter_map(|c| crate::ops::modifytable::rowop_epq::copy_outer_entry(gx, c)));
    out
}

/// A COPY row not built, refused by its scan's own kind: a JSON_TABLE / XMLTABLE row, a function row with a composite
/// member, a subquery over a ProjectSet (its SubqueryScan elided).
fn copy_kind(gx: &Gx<'_, '_>, node: i32, rti: u32) -> ! {
    let ps = gx.pipelines();
    let srf = |f: &dyn Fn(&SrfPlace) -> bool| ps.iter().flat_map(|p| p.ops.iter()).any(|o| matches!(o, Op::Srf(d) if f(&d.place)));
    let k = if ps.iter().any(|p| matches!(p.source, Source::TableFunc { scanrelid, .. } if u32::from(scanrelid) == rti)) {
        KindId::SrfTablefunc
    } else if srf(&|p| matches!(p, SrfPlace::From { scanrelid, .. } if u32::from(*scanrelid) == rti)) {
        KindId::SrfFunction
    } else if srf(&|p| matches!(p, SrfPlace::TargetList)) {
        KindId::SrfProjectset
    } else {
        shape(node, COPY_MARK)
    };
    crate::not_built!(node, crate::admit::refusal::Variant::Kind(k))
}

/// A marked relation the rechecking pipeline scans itself: the row is stored in a late marked-row site of that scan
/// site. The end is made before the frame numbers the source site, so the site's `of` is a draft (`DRAFT_OF`, pipeline
/// `k` in `index`) that `place_rows` fills.
fn own_pos(px: &mut Px<'_, '_>, k: usize, node: i32, m: &RowMark) -> MarkPos {
    // or the pipeline's own TABLESAMPLE scan of it
    let own = |s: &Source<'_>| scan_of(s).is_some_and(|(r, relid)| r == m.rti && relid == m.relid) || sample_of(s, m);
    if !own(&px.gx.pipelines()[k].source) {
        shape(node, crate::admit::refusal::READS_PRODUCT);
    }
    if sample_of(&px.gx.pipelines()[k].source, m) {
        fires::fire("epq.sample_ref"); // shapecheck fire signal (D3278 SAMPLE): a recheck substitutes a mark's row in a TABLESAMPLE scan
    }
    let mut d = SiteDesc::row_of(px.arena, DRAFT_OF, m.relid);
    d.index = k as u32;
    px.ext_mut::<CopySites>(Face::End).1.push_in((k, node));
    let site = px.add_late_site(d);
    MarkPos { site, relid: m.relid, col: m.ctid_col, copy: None, own: true, null_empty: true, of: None }
}

/// The embedded inner (its `Pipes` index) whose source is mark `m`'s relation's heap scan, when its nest is
/// `nest_joins`' in `k` or a rerun producer and every op before the nest hands on at most one row per substituted row;
/// else none: the mark is refused.
pub fn nest_scan(gx: &Gx<'_, '_>, k: usize, m: &RowMark) -> Option<usize> {
    let ps = gx.pipelines();
    let inners = ps.inners();
    let i = inners.iter().position(|x| scan_of(&x.1.source).is_some_and(|(r, relid)| r == m.rti && relid == m.relid))?;
    let (q, j) = inners[i].0;
    // or, for a write nest_write.rs `dml_form` or nest_ref.rs `chain` admits, a LEFT nest in its own pipeline: a NULL
    // row gives the null_empty site no row, so the recheck null-extends again
    let merge_left = |w: &gravity_decompose::ops::shared::modifytable::WriteDesc<'_>| w.cmd == gravity_program::Cmd::Merge && crate::ops::modifytable::nest_ref::chain(gx, k, w);
    let write = || ps[k].ops.iter().any(|o| matches!(o, Op::Write(w) if crate::ops::modifytable::nest_write::dml_form(gx, k, w).is_some() || merge_left(w)));
    // or a row lock's LEFT nest in its own pipeline, the same
    let lock = || ps[k].ops.iter().any(|o| matches!(o, Op::Lock(_)));
    let left = |o: &Op<'_>| q == k && nest_left_joins(o) && (write() || lock());
    // or an ANTI nest in the own pipeline of an UPDATE / DELETE: its rows carry the inner's ctid NULL, so the
    // recheck's re-open yields none and the target's newest version passes the anti join, as PostgreSQL's does
    let anti = |o: &Op<'_>| q == k && nest_anti_joins(o) && (ps[k].ops.iter().any(|o| matches!(o, Op::Write(w) if crate::ops::modifytable::nest_ref::chain(gx, k, w))) || write());
    // or a SEMI nest in the own pipeline of an UPDATE / DELETE: its row carries the first matching inner row's ctid,
    // and the recheck's re-open yields that row alone (REFRESH MATERIALIZED VIEW CONCURRENTLY's DELETE)
    let chain = || ps[k].ops.iter().any(|o| matches!(o, Op::Write(w) if crate::ops::modifytable::nest_ref::chain(gx, k, w)));
    let semi = |o: &Op<'_>| q == k && (nest_semi_joins(o) || nest_semi_deep(o)) && chain();
    // or a `nest_joins` nest inside the inner of such a SEMI nest of `k`
    let deep = |o: &Op<'_>| q >= ps.len() && nest_joins(o) && inners.get(q - ps.len()).is_some_and(|x| x.0 .0 == k && ps[k].ops.get(x.0 .1).is_some_and(nest_semi_deep)) && chain();
    // each of these hands on one row per substituted row: a row lock's INNER nest over a constant Result or its LEFT
    // nest over a marked relation's scan (JOINED inheritance's lock, a LEFT join per subclass table); a write's LEFT
    // or ANTI hash probe (its build reruns over the refetched row, or none) or LEFT nest in its own pipeline
    let left_write = |o: &Op<'_>| q == k && (left_joins(o) || matches!(o, Op::Join(JoinDesc::Probe { jointype: JoinType::JOIN_ANTI, .. }))) && write();
    let before = |o: &Op<'_>| one_row(o) || q == k && (nest_const(o) || nest_left_joins(o)) && lock() || left_write(o);
    // or a nest whose inner holds one Memoize, in its own pipeline
    let memo = |o: &Op<'_>| q == k && nest_memo_joins(o) && (lock() || ps[k].ops.iter().any(|o| matches!(o, Op::Write(w) if crate::ops::modifytable::nest_ref::chain(gx, k, w))));
    // or the write's own target nest before it (`update t .. from t t0 join u .. where t.ctid = t0.ctid`): opened once
    // over the target's newest version, one row
    let target = |i: usize| {
        q == k && ps.inner_of(k, i).is_some_and(|ik| ps[k].ops.iter().any(|o| matches!(o, Op::Write(w) if crate::ops::modifytable::nest_write::dml_form(gx, k, w) == Some(ik))))
    };
    let ok = q < ps.len() && (nest_joins(&ps[q].ops[j]) || memo(&ps[q].ops[j]) || left(&ps[q].ops[j]) || anti(&ps[q].ops[j]) || semi(&ps[q].ops[j])) && ps[q].ops[..j].iter().enumerate().all(|(i, o)| before(o) || target(i)) && (q == k || ps[q].desc.produces().is_some())
        || deep(&ps[q].ops[j]) && ps[q].ops[..j].iter().all(one_row);
    ok.then_some(ps.len() + i)
}

/// An INNER nested loop whose inner is a constant Result under filters, gates and projections (no scan, no mark:
/// PostgreSQL drops an RTE_RESULT's row mark). It hands on at most its one row per outer row; the recheck re-opens it
/// over the substituted outer row.
pub fn nest_const(o: &Op<'_>) -> bool {
    matches!(o, Op::Join(JoinDesc::Nest { jointype: JoinType::JOIN_INNER, inner, .. }) if matches!(inner.source, Source::Const) && inner.ops.iter().all(|o| matches!(o, Op::Filter(_) | Op::Gate(_) | Op::Project(_))))
}

/// Whether the products in `set` read past nest inner `q`'s entry are read only by its owner `k` through `q`: `q`
/// reads no slot but its own source's, no other pipeline outside `set` reads them, and `k` reads none by itself or
/// another inner (an owner consumes every slot its inners read).
pub(crate) fn only_through(gx: &Gx<'_, '_>, k: usize, q: usize, set: &[usize]) -> bool {
    let ps = gx.pipelines();
    let src = |p: usize, s: u8| matches!(ps[p].source, Source::Breaker { slot } if slot == s);
    let product = |c: usize, s: u8| (0..c).rev().find(|&p| ps[p].desc.produces() == Some(s)).is_some_and(|p| set.contains(&p));
    let op = |s: u8| {
        ps[k].ops.iter().any(|o| {
            matches!(o, Op::Join(JoinDesc::Probe { slot, .. } | JoinDesc::Merge { slot, .. }) if *slot == s)
                || matches!(o, Op::SetOp(gravity_decompose::ops::shared::setop::SetDesc::Set { right, .. }) if *right == s)
        })
    };
    let inners = ps.inners();
    let sibling = |s: u8| inners.iter().enumerate().any(|(i, x)| ps.len() + i != q && x.0 .0 == k && x.1.desc.consumes.contains(&s));
    let others = (0..ps.len()).filter(|&c| c != q && c != k && !set.contains(&c)).any(|c| ps[c].desc.consumes.iter().any(|&s| product(c, s)));
    let mine = ps[q].desc.consumes.iter().all(|&s| src(q, s));
    mine && !others && ps[k].desc.consumes.iter().all(|&s| !product(k, s) || !src(k, s) && !op(s) && !sibling(s))
}

/// In a late RowOf site of the scan site of nest inner or producer `ik`, numbered by now, never in that site: a pulled
/// Material still reads the scan, and takes each later row's block from its position.
fn inner_pos(px: &mut Px<'_, '_>, node: i32, m: &RowMark, ik: usize) -> MarkPos {
    let Some(s) = px.pipeline_site(ik) else { crate::refuse!(node, Reason::Bug { payload: "a marked relation whose scan site is not numbered before the recheck's pipeline" }) };
    if px.sites.get(s).is_none_or(|d| d.relation != m.relid) {
        shape(node, SWAPPED);
    }
    let site = px.add_late_site(SiteDesc::row_of(px.arena, s as u16, m.relid));
    MarkPos { site, relid: m.relid, col: m.ctid_col, copy: None, own: false, null_empty: true, of: Some(s) }
}

const DRAFT_OF: u16 = u16::MAX;

/// A late site `d` about to be numbered: a draft marked-row site takes its pipeline's source site. A pipeline without
/// one, or whose source site reads another relation (a join.buildside swap), refuses.
pub fn place_rows(px: &Px<'_, '_>, d: &mut SiteDesc) {
    if !matches!(d.kind, gravity_program::SiteKind::RowOf { of: DRAFT_OF }) {
        return;
    }
    let k = d.index as usize;
    let node = px.ext::<CopySites>(Face::End).and_then(|o| o.1.iter().find(|e| e.0 == k)).map_or(-1, |e| e.1);
    let Some(s) = px.pipeline_site(k) else { crate::refuse!(node, Reason::Bug { payload: "a marked relation's own scan without its site" }) };
    if px.sites.get(s).is_none_or(|x| x.relation != d.relation) {
        shape(node, SWAPPED);
    }
    d.kind = gravity_program::SiteKind::RowOf { of: s as u16 };
    d.index = 0;
}

/// One Face::End slot for: the copy sites the VALUES scans made (numbered after every source site, as exec's
/// positional host registry needs), the pipelines whose marked-row sites wait for their source site with the node a
/// refusal names, and the pipelines whose own source the recheck scans again whole.
pub struct CopySites<'g>(pub PgVec<'g, (u32, Rc<Cell<usize>>)>, PgVec<'g, (usize, i32)>, PgVec<'g, usize>, pub PgVec<'g, u32>);
crate::frame::px::ext_g!(CopySites<'g>, |m| CopySites(PgVec::new_in(m), PgVec::new_in(m), PgVec::new_in(m), PgVec::new_in(m)));

/// Names to exec epq.rs `rescans`, by source site once numbered, each pipeline whose own scan a recheck runs again
/// whole.
pub fn place_rescans(px: &mut Px<'_, '_>) {
    let mcx = px.mcx();
    let own: PgVec<'_, usize> = px.ext::<CopySites>(Face::End).map_or_else(|| PgVec::new_in(mcx), |c| mcx::to_vec_in(&c.2[..], mcx));
    for k in own {
        let Some(s) = px.pipeline_site(k) else { crate::refuse!(px.gx.pipelines()[k].node_id, Reason::Bug { payload: "a rescanned member's own scan without its site" }) };
        px.declare_proto(gravity_program::protos::Proto::new(gravity_program::protos::ProtoKind::Rescan, k as u16).site(s as i16));
    }
}

fn own_values(gx: &Gx<'_, '_>, q: usize, rti: u32) -> bool {
    matches!(gx.pipelines()[q].source, Source::Values { scanrelid, .. } if u32::from(scanrelid) == rti)
}

/// The op where pipeline `q` takes `rti`'s COPY row: 0 for its own VALUES scan, else its copy entry.
pub fn own_copy_at(gx: &Gx<'_, '_>, q: usize, rti: u32) -> Option<usize> {
    if own_values(gx, q, rti) {
        return Some(0);
    }
    gx.graph.record_rows.iter().find(|r| r.scanrelid == rti).and_then(|r| crate::rerun::epq::copy_row::boundary(gx, q, r))
}

fn own_copy(gx: &Gx<'_, '_>, q: usize, rti: u32) -> bool {
    own_copy_at(gx, q, rti).is_some()
}

/// `m` is a REFERENCE mark (no parent's, with its junk ctid) on pipeline `k`'s own heap range, index or bitmap scan,
/// and a nested loop runs before the write (a MERGE's plain source table, the target the nest's inner): the recheck's
/// outer yields the row refetched at its ctid alone.
pub(crate) fn nest_ref(gx: &Gx<'_, '_>, k: usize, m: &RowMark) -> bool {
    let p = &gx.pipelines()[k];
    let scan = scan_of(&p.source) == Some((m.rti, m.relid));
    let nest = p.ops.iter().take_while(|o| !matches!(o, Op::Write(_))).any(|o| matches!(o, Op::Join(JoinDesc::Nest { .. })));
    m.mark == RowMarkType::ROW_MARK_REFERENCE && !m.parent && m.ctid_col > 0 && m.lock == LockKind::None && scan && nest
}

/// A write or lock of the program marks `rti` ROW_MARK_COPY: its scan keeps a copy site.
pub fn copied(gx: &Gx<'_, '_>, rti: u32) -> bool {
    let copy = |m: &RowMark| m.rti == rti && m.mark == RowMarkType::ROW_MARK_COPY;
    gx.pipelines().iter().flat_map(|p| p.ops.iter()).any(|o| match o {
        Op::Write(w) => w.mark_descs.iter().any(copy),
        Op::Lock(d) => d.marks.iter().any(copy),
        _ => false,
    })
}

/// A heap scan source's (scanrelid, relid): range, index (not index-only), bitmap. A TABLESAMPLE scan of mark `m`'s
/// heap relation: substituted, it hands on the version at the position without asking the filter, as PostgreSQL's
/// SampleRecheck is true.
fn sample_of(s: &Source<'_>, m: &RowMark) -> bool {
    matches!(s, Source::Sample { am: Am::Heap, scanrelid, relid, .. } if u32::from(*scanrelid) == m.rti && *relid == m.relid)
}

fn scan_of(s: &Source<'_>) -> Option<(u32, u32)> {
    match s {
        Source::Range { am: Am::Heap, scanrelid, relid, .. } | Source::Bitmap { am: Am::Heap, scanrelid, relid, .. } | Source::Index { am: Am::Heap, scanrelid, relid, only: false, .. } => Some((u32::from(*scanrelid), *relid)),
        _ => None,
    }
}

/// Refuses a write's or lock's marks over an inheritance or partitioned parent (isParent), but for a write whose
/// REFERENCE families `write_families` takes: each child's mark is positioned at the arm that scans it and active only
/// where the row's `tableoid{rowmarkId}` names that child.
pub fn parent_mark(node: i32, marks: &[RowMark]) {
    if write_families(marks).is_none() {
        crate::refuse!(node, crate::admit::refusal::Reason::Shape { why: crate::admit::refusal::ShapeWhy("a write's REFERENCE mark over an inheritance or partitioned parent (the children carry the row: EPQ over the parent's arms)") })
    }
}

/// Each `(top parent's rti, its tableoid junk column)`: every mark REFERENCE, each family's marks sharing one
/// `tableoid{rowmarkId}` column and no two families one. `None` without a parent or for any other form.
fn write_families(marks: &[RowMark]) -> Option<Vec<(u32, i16)>> {
    let mut fams: Vec<(u32, i16)> = Vec::new(); // alloc: Program
    for m in marks.iter().filter(|m| m.parent || m.prti != m.rti) {
        let top = if m.parent && m.prti == m.rti { m.rti } else { m.prti };
        if m.mark != RowMarkType::ROW_MARK_REFERENCE || m.lock != LockKind::None || m.toid_col <= 0 {
            return None;
        }
        match fams.iter().find(|f| f.0 == top) {
            Some(f) if f.1 != m.toid_col => return None,
            Some(_) => {}
            None if fams.iter().any(|f| f.1 == m.toid_col) => return None,
            None => fams.push((top, m.toid_col)), // alloc: Program
        }
    }
    (!fams.is_empty()).then_some(fams)
}

/// May sit before a write or lock whose marks recheck: a hash or nested-loop join's inner probe.
pub fn joins(o: &Op<'_>) -> bool {
    matches!(o, Op::Join(JoinDesc::Probe { jointype: JoinType::JOIN_INNER, .. }))
}

/// An INNER nested loop whose inner is one heap scan (range, index, bitmap) under filters and projections: a recheck
/// opens it once over its substituted source.
pub fn nest_joins(o: &Op<'_>) -> bool {
    matches!(o, Op::Join(JoinDesc::Nest { jointype: JoinType::JOIN_INNER, inner, .. }) if scan_of(&inner.source).is_some() && inner.ops.iter().all(|o| matches!(o, Op::Filter(_) | Op::Project(_))))
}

/// A `nest_joins` nest whose inner holds one Memoize over its scan: the recheck's memo is a fresh, empty one, so its
/// lookup misses and the substituted scan runs once.
pub fn nest_memo_joins(o: &Op<'_>) -> bool {
    let memo = |o: &Op<'_>| matches!(o, Op::Join(JoinDesc::Memo { .. }));
    matches!(o, Op::Join(JoinDesc::Nest { jointype: JoinType::JOIN_INNER, inner, .. }) if scan_of(&inner.source).is_some() && inner.ops.iter().filter(|o| memo(o)).count() == 1 && inner.ops.iter().all(|o| memo(o) || matches!(o, Op::Filter(_) | Op::Project(_))))
}

/// As `nest_joins`, a LEFT nested loop: opened once over the substituted row, or none.
pub fn nest_left_joins(o: &Op<'_>) -> bool {
    matches!(o, Op::Join(JoinDesc::Nest { jointype: JoinType::JOIN_LEFT, inner, .. }) if scan_of(&inner.source).is_some() && inner.ops.iter().all(|o| matches!(o, Op::Filter(_) | Op::Project(_))))
}

/// As `nest_joins`, an ANTI nested loop (`DELETE .. WHERE NOT EXISTS (..)`): a recheck opens its inner over an empty
/// position, so no row.
pub fn nest_anti_joins(o: &Op<'_>) -> bool {
    matches!(o, Op::Join(JoinDesc::Nest { jointype: JoinType::JOIN_ANTI, inner, .. }) if scan_of(&inner.source).is_some() && inner.ops.iter().all(|o| matches!(o, Op::Filter(_) | Op::Project(_))))
}

/// As `nest_joins`, a SEMI nested loop: the row carries the first matching inner row's junk ctid, so a recheck opens
/// its inner over that row alone.
pub fn nest_semi_joins(o: &Op<'_>) -> bool {
    matches!(o, Op::Join(JoinDesc::Nest { jointype: JoinType::JOIN_SEMI, inner, .. }) if scan_of(&inner.source).is_some() && inner.ops.iter().all(|o| matches!(o, Op::Filter(_) | Op::Project(_))))
}

/// A SEMI nested loop whose inner is one heap scan under filters, projections and `nest_joins` nests (`DELETE .. WHERE
/// id IN (SELECT .. JOIN ..)`): the row carries the first match's junk ctids, so a recheck re-opens the inner over
/// those rows alone.
pub fn nest_semi_deep(o: &Op<'_>) -> bool {
    matches!(o, Op::Join(JoinDesc::Nest { jointype: JoinType::JOIN_SEMI, inner, .. }) if scan_of(&inner.source).is_some() && inner.ops.iter().any(nest_joins) && inner.ops.iter().all(|o| matches!(o, Op::Filter(_) | Op::Project(_)) || nest_joins(o)))
}

/// A row lock's LEFT hash probe or `nest_left_joins` nest. FOR UPDATE never applies to the nullable side, so the inner
/// relation's mark is a REFERENCE one, positioned `null_empty`.
pub fn left_joins(o: &Op<'_>) -> bool {
    matches!(o, Op::Join(JoinDesc::Probe { jointype: JoinType::JOIN_LEFT, .. })) || nest_left_joins(o)
}

/// Hands on at most one row per row it reads: a filter, gate, projection or SubPlan step, an INNER hash probe or a
/// `nest_joins` nest.
pub fn one_row(o: &Op<'_>) -> bool {
    matches!(o, Op::Filter(_) | Op::Gate(_) | Op::Project(_) | Op::SubPlan(_)) || joins(o) || nest_joins(o)
}

/// `joins`, an INNER merge join (its sorted inputs are producers the recheck reruns, one row each; a lock's stays
/// refused), or an ANTI probe, whose mark is `null_empty`: the recheck reruns its build empty.
pub fn write_joins(o: &Op<'_>) -> bool {
    joins(o) || matches!(o, Op::Join(JoinDesc::Merge { jointype: JoinType::JOIN_INNER, .. }) | Op::Join(JoinDesc::Probe { jointype: JoinType::JOIN_SEMI | JoinType::JOIN_ANTI, .. }))
}

/// A SubPlan step its join's qual reads, evaluated over each pair where PostgreSQL's join filter reaches it; a
/// recheck's rerun of the probe reads it again over the new version.
pub fn join_qual_sub(o: &Op<'_>) -> bool {
    matches!(o, Op::SubPlan(d) if d.site == gravity_decompose::ops::shared::subplan::SubSite::JoinQual)
}

fn shape(node: i32, why: ShapeWhy) -> ! {
    crate::refuse!(node, Reason::Shape { why })
}

/// Each mark's junk ctid (bi_hi, bi_lo, ip_posid) becomes its site's position, before the host call. A `null_empty`
/// mark's NULL ctid stores the empty position (offset 0: the substituted source finds no row), so the recheck
/// null-extends again, as EvalPlanQualFetchRowMark's no-row does; a COPY mark's NULL wholerow stores the empty copy
/// (datum 0).
pub fn store(b: &mut FunctionBuilder<'_>, env: &mut Env, row: &RowVals, node: i32, marks: &Marks) {
    let Some(tid) = marks.tid.as_ref() else { return };
    for (i, m) in marks.pos.iter().enumerate() {
        let Some(cr) = row.col(m.col) else { crate::refuse!(node, Reason::Bug { payload: "a mark's ctid column past the child's projection" }) };
        let gate = marks.gate.as_ref().and_then(|(of, cols)| cols.get(i).copied().filter(|&c| c > 0).map(|c| (c, of)));
        let mut cx = env.lx(b, node);
        let (d, null) = crate::rep::datum(&mut cx, cr, m.copy.as_ref().unwrap_or(tid));
        env.memo = cx.memo;
        // another leaf's row leaves this child's mark inactive (its position empty)
        let null = match gate {
            Some((col, of)) => {
                let Some(oc) = row.col(col) else { crate::refuse!(node, Reason::Bug { payload: "a family's tableoid column past the child's projection" }) };
                let mut cx = env.lx(b, node);
                let (o, onull) = crate::rep::datum(&mut cx, oc, of);
                env.memo = cx.memo;
                let rel = b.iconst(Type::I64, i64::from(m.relid));
                let other = b.icmp(gravity_ir::IntCond::Ne, o, rel);
                let off = b.int_bin(IntBinOp::Or, other, onull);
                b.int_bin(IntBinOp::Or, null, off)
            }
            None => null,
        };
        let (l_on, l_join) = (b.create_block(&[]), b.create_block(&[]));
        let s = site_off(m.site.get()) as i32;
        if !m.null_empty && m.copy.is_none() && gate.is_none() {
            b.cond_br(null, (l_join, &[]), (l_on, &[]));
        } else {
            let l_none = b.create_block(&[]);
            b.cond_br(null, (l_none, &[]), (l_on, &[]));
            b.switch_to(l_none);
            if m.copy.is_some() {
                let (l_empty, held) = (b.create_block(&[]), crate::rerun::epq::copy_row::copying(b, env, m.site.get()));
                b.cond_br(held, (l_join, &[]), (l_empty, &[]));
                b.switch_to(l_empty);
            }
            let (flags, rel, zero) = (b.iconst(Type::I32, (POS_VALID | POS_ROW) as i64), b.iconst(Type::I32, m.relid as i32 as i64), b.iconst(Type::I32, 0));
            b.store(env.ctx, s + site::POS_FLAGS as i32, flags);
            b.store(env.ctx, s + site::POS_REL as i32, rel);
            b.store(env.ctx, s + site::POS_BLOCK as i32, zero);
            b.br(l_join, &[]);
        }
        b.switch_to(l_on);
        if m.copy.is_some() {
            // on a recheck node the site already holds the stopped row (`POS_COPY`): kept, since a store would clear
            // the flag and the pipeline's own VALUES scan would go on past that one row
            let (l_store, held) = (b.create_block(&[]), crate::rerun::epq::copy_row::copying(b, env, m.site.get()));
            b.cond_br(held, (l_join, &[]), (l_store, &[]));
            b.switch_to(l_store);
            // the record's image lives in the build the stopped row was probed against, which the stopped node keeps
            // through the recheck
            let flags = b.iconst(Type::I32, (POS_VALID | POS_ROW) as i64);
            b.store(env.ctx, s + site::POS_FLAGS as i32, flags);
            b.store_unaligned(env.ctx, s + site::POS_REL as i32, d);
            b.br(l_join, &[]);
            b.switch_to(l_join);
            continue;
        }
        let p = b.conv(ConvOp::IntToPtr, Type::Ptr, d);
        let (hi, lo, off) = (b.load_zext(Type::I16, p, 0), b.load_zext(Type::I16, p, 2), b.load_zext(Type::I16, p, 4));
        let sixteen = b.iconst(Type::I64, 16);
        let hi = b.int_bin(IntBinOp::Shl, hi, sixteen);
        let block = b.int_bin(IntBinOp::Or, hi, lo);
        let off = b.conv(ConvOp::Trunc, Type::I32, off);
        let sixteen = b.iconst(Type::I32, 16);
        let off = b.int_bin(IntBinOp::Shl, off, sixteen);
        let flags = b.iconst(Type::I32, (POS_VALID | POS_ROW) as i64);
        let w0 = b.int_bin(IntBinOp::Or, off, flags);
        b.store(env.ctx, s + site::POS_FLAGS as i32, w0);
        let rel = b.iconst(Type::I32, m.relid as i32 as i64);
        b.store(env.ctx, s + site::POS_REL as i32, rel);
        let blk = b.conv(ConvOp::Trunc, Type::I32, block);
        b.store(env.ctx, s + site::POS_BLOCK as i32, blk);
        b.br(l_join, &[]);
        b.switch_to(l_join);
    }
    // no position (the flags word with the offset beside it, one 32-bit store): the recheck's rerun scans the member
    // whole
    for s in marks.rescan.iter() {
        let zero = b.iconst(Type::I32, 0);
        b.store(env.ctx, site_off(s.get()) as i32 + site::POS_FLAGS as i32, zero);
    }
}

/// The pipelines that build the sets only the check option probes of pipeline `k`'s write read, and to a fixpoint a
/// product only those read. PostgreSQL evaluates a check option after EvalPlanQual in the main executor state, with
/// the hash table built at the option's first probe: the recheck steps past these builds and the check probes the set
/// as built. A set another op reads is not one of these.
fn wco_sets<'g>(gx: &Gx<'g, '_>, k: usize) -> PgVec<'g, usize> {
    use gravity_decompose::ops::shared::subplan::{refers, refers_list};
    use gravity_decompose::ops::shared::subplan::SubForm;
    let ps = gx.pipelines();
    let pk = &ps[k];
    let Some(w) = pk.ops.iter().find_map(|o| if let Op::Write(w) = o { Some(w) } else { None }) else { return PgVec::new_in(gx.mcx) };
    let other = |id: i32| pk.ops.iter().any(|o| match o {
        Op::Filter(n) | Op::Gate(n) => refers(*n, id),
        Op::Project(l) => refers_list(l, id),
        Op::Join(j) => j.qual().is_some_and(|l| refers_list(l, id)) || j.keys().is_some_and(|l| refers_list(l, id)),
        Op::Window(wd) | Op::Running(RunningDesc { win: wd, .. }) => wd.functions.iter().any(|f| refers_list(&f.func.args, id)),
        Op::Srf(s) => refers_list(s.tlist, id) || s.functions.iter().any(|f| refers(f.node, id)),
        // an upsert's or MERGE's own lists: not a check option's alone
        Op::Write(d) => d.on_conflict.is_some() || d.merge.is_some(),
        _ => false,
    });
    let slots: PgVec<'_, u8> = pk.ops.iter().filter_map(|o| match o {
        Op::SubPlan(d) if w.checks.iter().any(|c| refers(c.qual, d.plan_id)) && !other(d.plan_id) => match d.form {
            SubForm::Hashed { slot } => Some(slot),
            _ => None,
        },
        _ => None,
    }).collect_in(gx.mcx);
    if slots.is_empty() {
        return PgVec::new_in(gx.mcx);
    }
    let mut out: PgVec<'_, usize> = (0..ps.len()).filter(|&q| q != k && ps[q].desc.produces().is_some_and(|s| slots.contains(&s))).collect_in(gx.mcx);
    // (a join inside the set's subquery)
    let only = |out: &[usize], q: usize| ps[q].desc.produces().is_some_and(|s| {
        let mut readers = (0..ps.len()).filter(|&r| ps[r].desc.consumes.iter().any(|&c| c == s)).peekable();
        readers.peek().is_some() && readers.all(|r| out.contains(&r))
    });
    while let Some(q) = (0..ps.len()).find(|&q| q != k && !out.contains(&q) && only(&out[..], q)) {
        out.push_in(q);
    }
    out
}

/// Pipeline `q` is one of a write's `wco_sets`: a recheck neither rebuilds nor resets it.
pub fn wco_skipped(gx: &Gx<'_, '_>, q: usize) -> bool {
    // found once in the graph's lowering, not again for each `q`
    let key = crate::memo::key_of(&gx.graph.pipelines);
    let sets = crate::memo::read(key, |m| m.wco.clone()).map(|x| {
        x.unwrap_or_else(|| {
            let all: std::rc::Rc<[(u32, Box<[u32]>)]> = (0..gx.pipelines().len()) // alloc: Program
                .filter_map(|k| {
                    let s = wco_sets(gx, k);
                    (!s.is_empty()).then(|| (k as u32, s.into_iter().map(|q| q as u32).collect())) // alloc: Program
                })
                .collect();
            crate::memo::write(key, |m| m.wco = Some(all.clone()));
            all
        })
    });
    match sets {
        Some(sets) => sets.iter().any(|(k, s)| *k as usize != q && s.contains(&(q as u32))),
        None => (0..gx.pipelines().len()).any(|k| k != q && wco_sets(gx, k).contains(&q)),
    }
}
