//! Whether a group key can be NULL: else its record keeps no null flags.
use super::emit_group::{feed, key_col};
use crate::graph::Gx;
use gravity_decompose::ops::shared::agg::KeyDecl;
use gravity_decompose::Op;
use types_nodes::primnodes::{Var, OUTER_VAR};

/// Not a NOT NULL column of the scan (or dense.range's form of one, `projected`), nor one the plan never makes NULL.
pub(crate) fn key_nullable(gx: &Gx<'_, '_>, producer: usize, k: &KeyDecl<'_>) -> bool {
    let e = crate::props::code::projected(gx, producer, k.expr.node()).unwrap_or(k.expr.node());
    let Some(v) = crate::table::face::range_x(gx.catalog, e)
        .unwrap_or(e)
        .as_var()
    else {
        return true;
    };
    !not_null_col(gx, producer, v) && !never_null_col(gx, producer, k)
}

/// By the key's column of `p`'s last projection: its own Var numbers the row before.
fn never_null_col(gx: &Gx<'_, '_>, p: usize, k: &KeyDecl<'_>) -> bool {
    let Some(c) = key_col(gx, p, k).filter(|c| (1..=64).contains(c)) else {
        return false;
    };
    let last = feed(gx, p, k)
        .iter()
        .rev()
        .find(|op| !matches!(op, Op::Filter(_)));
    matches!(last, Some(Op::Project(l)) if gx.never_null(p, l) >> (c - 1) & 1 != 0)
}

/// `v` is a NOT NULL column of `p`'s scan, or of the scan under the Sort `p` drains, no join
/// between (its nullable side's NULL).
fn not_null_col(gx: &Gx<'_, '_>, p: usize, v: &Var<'_>) -> bool {
    let pl = &gx.pipelines()[p];
    if let Some((scanrelid, relid, _)) = pl.source.relation() {
        return v.varno == scanrelid as i32
            && v.varlevelsup == 0
            && gx.facts.att(relid, v.varattno).is_some_and(|a| a.notnull);
    }
    let gravity_decompose::Source::Breaker { slot } = pl.source else {
        return false;
    };
    if v.varno != OUTER_VAR
        || v.varlevelsup != 0
        || !pl
            .ops
            .iter()
            .all(|op| matches!(op, Op::Filter(_) | Op::Project(_)))
    {
        return false;
    }
    // the key's column in the drained row
    let mut a = v.varattno;
    for l in pl
        .ops
        .iter()
        .rev()
        .filter_map(|op| {
            if let Op::Project(l) = op {
                Some(*l)
            } else {
                None
            }
        })
        .skip(1)
    {
        let Some(w) = crate::props::code::entry(l, a)
            .and_then(|e| e.as_var())
            .filter(|w| w.varno == OUTER_VAR && w.varlevelsup == 0)
        else {
            return false;
        };
        a = w.varattno;
    }
    let Some(u) = gx.life_of(p, slot).map(|l| &gx.pipelines()[l.0 as usize]) else {
        return false;
    };
    let Some((s, Op::Sort(d))) = u
        .ops
        .iter()
        .enumerate()
        .find(|(_, op)| matches!(op, Op::Sort(_)))
    else {
        return false;
    };
    if !u.ops[..s]
        .iter()
        .all(|op| matches!(op, Op::Filter(_) | Op::Project(_)))
    {
        return false;
    }
    let Some((scanrelid, relid, _)) = u.source.relation() else {
        return false;
    };
    let mut e = crate::props::code::entry(d.tlist, a);
    if let Some(w) = e
        .and_then(|e| e.as_var())
        .filter(|w| w.varno == OUTER_VAR && w.varlevelsup == 0)
    {
        e = u.ops[..s]
            .iter()
            .rev()
            .find_map(|op| {
                if let Op::Project(l) = op {
                    Some(*l)
                } else {
                    None
                }
            })
            .and_then(|l| crate::props::code::entry(l, w.varattno));
    }
    e.and_then(|e| e.as_var()).is_some_and(|w| {
        w.varno == scanrelid as i32
            && w.varlevelsup == 0
            && gx.facts.att(relid, w.varattno).is_some_and(|a| a.notnull)
    })
}
