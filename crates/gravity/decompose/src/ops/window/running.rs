//! Road `win.running`: a WindowAgg whose functions need no row but the current and the last one keeps no partition: over
//! an input in its order each row goes on with its values as it comes (lowerv4 ops/window/running.rs, `Op::Running`).
//! row_number(), lag() of by-value columns, and an aggregate over the rows so far (a count, or a state of a few words:
//! `ops::agg::running`) are such functions. Anything else, and every shape this file does not name, keeps the partition buffer.
use types_nodes::primnodes::{ParamKind, OUTER_VAR};
use types_nodes::{Node, NodeTag};

use super::{WinFn, WinFnKind, WindowDesc};
use crate::catalog::typefacts::{facts_of, FIRST_NORMAL_OID};
use crate::effects::{code_may_write, expr_acts, of_plan, Cx};
use crate::graph::{Op, OrderKey, Source};
use crate::ledger::Kind;
use crate::ops::shared::agg::AggDecl;
use crate::ops::shared::append::AppendDesc;
use crate::ops::shared::sort::{read_out, ReadOut};
use crate::ops::shared::window::{Exclude, FrameBound, FrameMode};
use crate::ops::{TieDesc, TIE_SOURCES};
use crate::walk::{Builder, Open};
use gravity_abi::breaker::BreakerKind;
use gravity_program::ArenaVec;
use types_nodes::plannodes::WindowAgg;

pub const ROAD: &str = "win.running";

/// `lag(anyelement)`, `count(*)` and `count("any")`.
const LAG: u32 = 3106;
const COUNT: [u32; 2] = [2803, 2147];

pub struct RunningDesc<'p> {
    pub win: WindowDesc<'p>,
    /// Each function's fold, `None` for one that is no aggregate and for a count.
    pub folds: ArenaVec<Option<AggDecl<'p>>>,
    /// The partition keys (none: one partition), the input ordered by them.
    pub part: TieDesc,
    /// The step is PostgreSQL's only for a reader that takes every row (`Px::whole_read`): PostgreSQL's aggregate reads one
    /// input row past the current one, which may raise.
    pub whole: bool,
    /// The Incremental Sort above, by the partition keys and then this running count of the step's, is none: the rows stand in
    /// that order (ops/sort/standing.rs).
    pub rises: Option<OrderKey>,
}

impl RunningDesc<'_> {
    /// What the program's key takes of the step besides its nodes and partition keys.
    pub fn key(&self, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        self.win.dump(out)?;
        for a in self.folds.iter().flatten() {
            write!(out, " {:?} {} {}", a.reg, a.scale, a.dscale_slot)?;
        }
        Ok(())
    }
}

/// The most columns a lag's argument is kept as.
const LAG_COLUMNS: usize = 8;

/// The input's columns `lag`'s argument reads, each once with its type, and how many; `None` where it reads anything else.
pub fn lag_columns(f: &WinFn<'_>) -> Option<([(i16, u32); LAG_COLUMNS], usize)> {
    let (mut cols, mut n) = ([(0, 0); LAG_COLUMNS], 0);
    let mut plain = true;
    let known = crate::expr::walk(f.func.args.iter().next()?, &mut |x| {
        if let Some(v) = x.as_var() {
            plain &= v.varno == OUTER_VAR && v.varlevelsup == 0 && v.varattno > 0;
            if plain && !cols[..n].iter().any(|&(c, _)| c == v.varattno) {
                plain = n < LAG_COLUMNS;
                if plain {
                    cols[n] = (v.varattno, v.vartype);
                    n += 1;
                }
            }
        }
        plain
    });
    (known && plain).then_some((cols, n))
}

/// No two rows of window `w` are equal in its partition and order keys: its input is one scan of a table, sorted or
/// gathered, and a unique index of the table lies within the keys.
fn untied<'p>(b: &Builder<'p, '_>, w: &'p WindowAgg<'p>) -> bool {
    let mut below = w.plan.lefttree;
    let Some(tlist) = below.and_then(|c| c.as_plan()).map(|c| &c.targetlist) else {
        return false;
    };
    while let Some(n) = below {
        match n.node_tag() {
            NodeTag::T_Sort
            | NodeTag::T_IncrementalSort
            | NodeTag::T_Gather
            | NodeTag::T_GatherMerge => below = n.as_plan().and_then(|p| p.lefttree),
            NodeTag::T_SeqScan
            | NodeTag::T_IndexScan
            | NodeTag::T_IndexOnlyScan
            | NodeTag::T_BitmapHeapScan => break,
            _ => return false,
        }
    }
    let part = w.partColIdx.iter().zip(w.partOperators).zip(w.partCollations);
    let order = w.ordColIdx.iter().zip(w.ordOperators).zip(w.ordCollations);
    let mut keys = ArenaVec::new_in(b.arena);
    for ((&col, &op), &coll) in part.chain(order) {
        let at = usize::try_from(col - 1).ok().filter(|&i| i < tlist.len());
        if let Some(t) = at.and_then(|i| tlist.nth(i).as_target_entry()) {
            keys.push((t.expr, op, coll));
        }
    }
    below.is_some()
        && keys
            .iter()
            .any(|&(e, ..)| crate::facts::passenger::unique_determined(b, &keys, e))
}

/// What `part` finds: the partition keys, `RunningDesc::whole` and `RunningDesc::folds`.
pub(super) type Part<'p> = (TieDesc, bool, ArenaVec<Option<AggDecl<'p>>>);

/// WindowAgg `w` over `open` as a step without a buffer, `None` for the buffer. `none`: the input raises before its first
/// row or has none.
pub(super) fn part<'p>(b: &Builder<'p, '_>, w: &'p WindowAgg<'p>, open: &Open<'p>, functions: &[WinFn<'p>], none: bool, k: Kind) -> Option<Part<'p>> {
    let id = w.plan.plan_node_id;
    if none || w.partNumCols <= 0 && w.ordNumCols <= 0 || !w.runCondition.is_nil() || !w.plan.qual.is_nil() || w.partOperators.iter().any(|&o| o >= FIRST_NORMAL_OID) {
        return None;
    }
    // one row handed on per row of the source: a resumed step tells them apart by the source's cursor
    let source = match open.source {
        Source::Index { .. } => true,
        Source::Breaker { slot } => crate::breakers::decl_of(&b.graph, slot).is_some_and(|d| d.breaker.kind == BreakerKind::Sort),
        _ => false,
    };
    // a merge's reader hands on a row of its slot's run too (lowerv4 ops/append/merge.rs)
    let merge = |o: &Op<'p>| matches!(o, Op::Append(AppendDesc::Merge { prune: None, .. }));
    if !source || open.union.is_some() || !open.ops.iter().all(|o| matches!(o, Op::Project(_) | Op::Filter(_)) || merge(o)) {
        return None;
    }
    let counts = |f: &WinFn<'p>| COUNT.contains(&f.func.winfnoid);
    let plain = |f: &WinFn<'p>| match f.kind {
        WinFnKind::RowNumber => true,
        WinFnKind::Lag => {
            let word = |typ: u32| facts_of(b.facts, typ).is_some_and(|t| t.byval && t.typlen > 0);
            f.func.winfnoid == LAG && word(f.func.wintype) && lag_columns(f).is_some_and(|(c, n)| c[..n].iter().all(|&(_, typ)| word(typ)))
        }
        WinFnKind::Aggregate => {
            let c = &f.cursor;
            matches!((&c.start, &c.end, c.exclude), (FrameBound::UnboundedPreceding, FrameBound::CurrentRow, Exclude::None)) && (c.mode == FrameMode::Rows || untied(b, w))
        }
        _ => false,
    };
    let cx = Cx::new(b.stmt, b.facts, b.arena);
    // what runs a row at a time here ran after the whole input there: nothing of it may act, and a SubPlan or an executor
    // parameter keeps the form its readers know
    let still = |n: Node<'p>| {
        let mut known = true;
        crate::expr::walk(n, &mut |x| {
            known &= x.as_param().is_none_or(|p| p.paramkind != ParamKind::PARAM_EXEC);
            known
        });
        known && !crate::expr::has_subplan(n) && !expr_acts(&cx, n) && !code_may_write(b.facts, n)
    };
    if !functions.iter().all(plain) || !functions.iter().all(|f| still(f.node)) || !w.plan.targetlist.iter().all(still) {
        return None;
    }
    let mut folds = ArenaVec::new_in(b.arena);
    for f in functions.iter() {
        folds.push(match f.kind {
            WinFnKind::Aggregate if !counts(f) => Some(crate::ops::agg::running::of(b, open, f.func, k, id)?),
            _ => None,
        });
    }
    let child = of_plan(&cx, w.plan.lefttree?);
    if child.acts {
        return None;
    }
    let ahead = child.may_raise && functions.iter().any(|f| f.kind == WinFnKind::Aggregate);
    let whole = match ahead.then(|| read_out(b, id)) {
        None | Some(ReadOut::First) => false,
        Some(ReadOut::Whole) if !b.graph.partial => true,
        Some(_) => return None,
    };
    let tie = match w.partNumCols {
        n if n > 0 => crate::ops::first_of_run(b, open, (w.partColIdx, w.partOperators, w.partCollations), false, k, id).ok()?,
        _ => TieDesc { keys: ArenaVec::new_in(b.arena), colls: ArenaVec::new_in(b.arena), rows: ArenaVec::new_in(b.arena), over: TIE_SOURCES.iter().position(|s| (s.is)(b, open))? as u8 },
    };
    // asked last: only a window that takes the road is mapped again without it (hosts facts.rs `buffer_windows`)
    b.facts.default_on_road_on(ROAD).then_some((tie, whole, folds))
}
