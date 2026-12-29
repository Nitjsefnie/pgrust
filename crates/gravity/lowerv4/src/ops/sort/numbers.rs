//! A run's `numeric(p, s)` columns held as their mantissas, one exact word each. A stored value past it raises, and the
//! statement runs again in plan order, where the row keeps copies.
use gravity_decompose::effects::{licence, Departure, Effects, Licence};
use gravity_decompose::facts::number;
use gravity_decompose::join::JoinDesc;
use gravity_decompose::ops::shared::sort::SortForm;
use gravity_decompose::Op;
use gravity_fn::agg_final::NO_MANTISSA;
use gravity_ir::builder::FunctionBuilder;
use gravity_ir::{IntBinOp, IntCond, Type};
use gravity_program::{Home, NumForm, NumTypmod, Rep, Until};
use mcx::{CollectIn, PgVec};
use types_nodes::list::NodeList;

use crate::cell::{Cell, CellHome, CellLife, Row};
use crate::effects::visible::{hashjoin::acting_user_fn, sort::feeds_user_sort};
use crate::face::runs::{Form, Shape};
use crate::frame::env::Env;
use crate::frame::px::Px;
use crate::frame::row::RowVals;
use crate::graph::Gx;
use crate::ops::agg::numeric::num_word;
use crate::rep::word::datum::off_lane;
use crate::rerun::sets::{in_owner_set, in_term_set};

/// The columns of `cols`, the row sort pipeline `k` stores, held as mantissas.
pub(crate) fn of(gx: &Gx<'_, '_>, k: usize, cols: &NodeList<'_>) -> Vec<Option<NumTypmod>> {
    let key = crate::memo::key_of(&gx.graph.pipelines);
    if let Some(Some(known)) = crate::memo::read(key, |m| {
        m.numbers.iter().find(|x| x.0 == k).map(|x| x.1.clone())
    }) {
        return known;
    }
    let stmt = gx
        .graph
        .stmt
        .filter(|s| serves(gx, k) && number::before_rows(s, cols));
    let of = |c| stmt.and_then(|s| number::number(s, gx.facts, cols, c));
    let out: Vec<_> = (0..cols.len()).map(of).collect(); // alloc: Program
    crate::memo::write(key, |m| m.numbers.push((k, out.clone()))); // alloc: Program
    out
}

pub(crate) fn column(gx: &Gx<'_, '_>, k: usize, a: i16) -> Option<Rep> {
    let l = gx.pipelines()[k].ops.iter().rev().find_map(|op| {
        if let Op::Project(l) = op {
            Some(*l)
        } else {
            None
        }
    })?;
    let facts = of(gx, k, l)
        .get(usize::try_from(a).ok()?.checked_sub(1)?)
        .copied()??;
    Some(rep(facts))
}

pub(crate) fn rep(facts: NumTypmod) -> Rep {
    Rep::PackedNum {
        facts,
        form: NumForm::Word,
    }
}

fn licensed(gx: &Gx<'_, '_>) -> Option<Licence> {
    licence(
        Effects {
            acts: gx.graph.acts,
            ..Effects::RAISES
        },
        Departure::Ahead,
    )
    .ok()
}

/// Sort pipeline `k` raises under its licence where its run is of `s`.
pub(crate) fn hold(px: &mut Px<'_, '_>, k: usize, s: &Shape) {
    if s.cols.iter().any(|c| matches!(c.form, Form::Num(_))) {
        licensed(px.gx).iter().for_each(|l| px.licensed(k, l));
    }
}

/// A full sort in its types' own orders, before any row leaves, whose one reader compares its rows with no others.
fn serves(gx: &Gx<'_, '_>, k: usize) -> bool {
    let ps = gx.pipelines();
    let Some(Op::Sort(d)) = ps
        .get(k)
        .filter(|_| k < ps.len())
        .and_then(|p| p.ops.last())
    else {
        return false;
    };
    let own = |r: usize| !in_owner_set(gx, r) && !in_term_set(gx, r);
    // it may need PostgreSQL's comparator calls (exact_feed.rs `shape`)
    let distinct = |r: usize| {
        gx.graph
            .groups
            .iter()
            .any(|g| g.producer.0 as usize == r && g.aggs.iter().any(|a| a.mods.distinct > 0))
    };
    matches!(d.form, SortForm::Runs)
        && d.presorted == 0
        && super::lower::union_arm(&ps[k]).is_none()
        && !d.keys.iter().any(|x| x.compare_fn() || x.no_proc.is_some())
        && super::exact_feed::one_reader(gx, k).is_some_and(|r| {
            own(k)
                && own(r)
                && !distinct(r)
                && !ps[r]
                    .ops
                    .iter()
                    .any(|o| matches!(o, Op::Join(JoinDesc::Merge { .. })))
        })
        && !feeds_user_sort(gx, k)
        && !gravity_decompose::effects::unscaling()
        && licensed(gx).is_some()
        && gx.ahead_of_rows(k)
        && !acting_user_fn(gx, k)
}

/// `row` with the columns `s` holds as mantissas read so.
pub(crate) fn read<'e>(
    b: &mut FunctionBuilder<'_>,
    env: &mut Env<'e, '_>,
    row: &RowVals<'_>,
    s: &Shape,
) -> Option<RowVals<'e>> {
    if !s.cols.iter().any(|c| matches!(c.form, Form::Num(_))) {
        return None;
    }
    let n = s.cols.len();
    let mut cells: PgVec<'e, Cell> = mcx::reserved_in(n, env.mcx);
    let mut vals = mcx::reserved_in(n, env.mcx);
    for (c, col) in s.cols.iter().enumerate() {
        let cr = row.col(c as i16 + 1)?;
        let Form::Num(facts) = col.form else {
            cells.push(*cr.cell); // alloc: Program
            vals.push((cr.val, cr.null)); // alloc: Program
            continue;
        };
        let (m, null, _) = num_word::word(b, env, cr, facts.scale, false);
        let none = b.iconst(Type::I64, NO_MANTISSA);
        let (past, yes) = (b.icmp(IntCond::Eq, m, none), b.bconst(true));
        let there = b.int_bin(IntBinOp::Xor, null, yes);
        let bad = b.int_bin(IntBinOp::And, past, there);
        num_word::raise(b, env, bad, 0);
        let life = CellLife {
            until: Until::Statement,
            home: CellHome::Lane(Home::Word),
        };
        cells.push(Cell {
            rep: rep(facts),
            num: facts,
            life,
            at: off_lane(cr.cell.at),
            ..*cr.cell
        }); // alloc: Program
        vals.push((m, cr.null.map(|_| null))); // alloc: Program
    }
    let cols = (0..n as u16).map(Some).collect_in(env.mcx);
    Some(RowVals {
        row: Row { cells },
        vals,
        cols,
        carry: row.carry.copy_in(env.mcx),
        next: row.next,
        at: row.at,
    })
}
