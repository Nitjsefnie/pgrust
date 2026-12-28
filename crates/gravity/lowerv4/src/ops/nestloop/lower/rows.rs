//! The row a nest hands on, and the values a later set gives.
use super::*;

pub(super) fn later_set(b: &mut FunctionBuilder<'_>, env: &Env) -> Option<Value> {
    let later: PgVec<'_, i32> = env
        .expands
        .iter()
        .filter(|e| env.step.is_some_and(|j| e.0 > j))
        .map(|e| e.1)
        .collect_in(env.mcx);
    any_set(b, env, later)
}

pub(super) fn any_set(
    b: &mut FunctionBuilder<'_>,
    env: &Env,
    offs: impl IntoIterator<Item = i32>,
) -> Option<Value> {
    let mut set = None;
    for o in offs {
        let w = env.load_word(b, o);
        set = Some(set.map_or(w, |a| b.int_bin(IntBinOp::Or, a, w)));
    }
    Some(b.icmp(IntCond::Ne, set?, env.zero))
}

/// The outer row's cells then the inner's, which live at most the row: the inner's window moves on.
#[allow(clippy::type_complexity)]
pub(crate) fn joined<'r, 'm>(
    outer: &RowVals<'r>,
    inner: (&[Cell], &[(Value, Option<Value>)], &[Option<u16>]),
    carry: &Carry,
    mcx: Mcx<'m>,
) -> (RowVals<'r>, PgVec<'m, Option<u16>>) {
    let base = outer.row.cells.len();
    let mut r = RowVals {
        row: outer.row.clone(),
        vals: outer.vals.clone(),
        cols: outer.cols.clone(),
        carry: carry.copy_in(*outer.vals.allocator()),
        next: outer.at,
        at: outer.at,
    };
    for (c, &v) in inner.0.iter().zip(inner.1.iter()) {
        let mut c = *c;
        if matches!(c.life.until, Until::Window | Until::Part | Until::Life) {
            c.life.until = Until::Row;
        }
        r.row.cells.push_in(c);
        r.vals.push_in(v);
    }
    let map = inner
        .2
        .iter()
        .map(|c| c.map(|k| (base + k as usize) as u16))
        .collect_in(mcx);
    (r, map)
}

/// An inner row all NULL: a lane cell's value is an address its reader loads before it tests NULL, so it is a zero word here.
pub(crate) fn null_row<'e>(
    b: &mut FunctionBuilder<'_>,
    env: &Env<'e, '_>,
    cells: &[Cell],
    types: &[Type],
) -> (PgVec<'e, Cell>, PgVec<'e, (Value, Option<Value>)>) {
    let t = b.bconst(true);
    let vals: PgVec<'e, (Value, Option<Value>)> = cells
        .iter()
        .zip(types.iter())
        .map(|(c, &ty)| match c.at {
            At::Lane(_) => (env.zero, Some(t)),
            _ => (b.const_raw(ty, 0), Some(t)),
        })
        .collect_in(env.mcx);
    let cells: PgVec<'e, _> = cells
        .iter()
        .map(|&c| Cell {
            life: CellLife {
                until: Until::Row,
                home: CellHome::FrameSlot,
            },
            at: match c.at {
                At::Lane(l) => At::Value(l.attno),
                a => a,
            },
            null: Nullable::Maybe,
            ..c
        })
        .collect_in(env.mcx);
    (cells, vals)
}
