//! A num.window tree's row whose datum lies past its column's typmod (a user's cast function that takes the typmod stored
//! it), by PostgreSQL's own numeric arithmetic. Hooks / levers: -. Owner M1-FOLD. Registers nothing.
//!
//! The tree's words are sized by the typmods' digits, so such a leaf is flagged in the place of its sentinel's test
//! (num_window.rs `column`) and its row leaves the tree's cold block here (`split`): each node is one host call over
//! images in stack slots (raw.rs `exact`), a NULL the pointer 0, a CASE the arm its selectors took. The value enters the
//! class's fold as any term does, its range tested: `home`, the record's slot, where the accumulators are carried in
//! registers under a window guard that counts on the typmods' digits (plain.rs `window_guard`).
use gravity_decompose::catalog::numeric::{F_NUMERIC_ADD, F_NUMERIC_MUL, F_NUMERIC_SUB};
use gravity_decompose::ops::shared::agg::{AggDecl, NONE};
use gravity_ir::builder::FunctionBuilder;
use gravity_ir::{Block, HostFlags, IntBinOp, IntCond, Type, Value};
use mcx::{CollectIn, PgVec};

use crate::admit::refusal::Reason;
use crate::face::fold::{Acc, FoldClass, WideTerm};
use crate::frame::env::Env;
use crate::frame::row::RowVals;
use crate::ops::agg::numeric::num_word::{digits_test, Term};
use crate::ops::agg::numeric::raw::exact as raw;
use crate::ops::agg::numeric::strategies::num_tree::Tree;
use crate::ops::agg::numeric::strategies::num_window::{sext, Val};

/// The rows of one term whose value `v` a leaf spoils, waiting in their block.
pub(crate) struct Past<'v> {
    at: Block,
    v: Val<'v>,
}

/// In the cold block of a row with a flagged leaf of `v`: a row with a datum the typmod's digits do not hold branches to the
/// block returned, the builder goes on with the rest (specials alone). `None`: `v` reads no such datum.
pub(crate) fn split<'v>(b: &mut FunctionBuilder<'_>, env: &Env, v: &Val<'v>) -> Option<Past<'v>> {
    let past = leaves(b, env, v)?;
    let (at, rest) = (b.create_block(&[]), b.create_block(&[]));
    b.mark_cold(at);
    b.cond_br(past, (at, &[]), (rest, &[]));
    b.switch_to(rest);
    Some(Past { at, v: v.clone() })
}

/// Whether a live datum leaf under `v` is no special and past its digits (or past a word, or at another scale).
fn leaves(b: &mut FunctionBuilder<'_>, env: &Env, v: &Val<'_>) -> Option<Value> {
    crate::stack_check();
    let own = v.raw.and_then(|(m, on, digits)| {
        let past = digits_test(b, m, digits?, IntCond::Uge);
        let past = b.int_bin(IntBinOp::And, past, on);
        let sp = crate::ops::agg::numeric::num_word::code_of(b, env, m);
        let fin = b.icmp(IntCond::Eq, sp, env.zero);
        Some(b.int_bin(IntBinOp::And, past, fin))
    });
    v.kids.iter().fold(own, |a, k| match (a, leaves(b, env, k)) {
        (Some(x), Some(y)) => Some(b.int_bin(IntBinOp::Or, x, y)),
        (x, y) => x.or(y),
    })
}

/// `hot` folds the rows of the builder's block into `acc`; the rows of `past` fold `t`'s exact value into `home`, or `acc`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fold(b: &mut FunctionBuilder<'_>, env: &mut Env, row: &RowVals, a: &AggDecl<'_>, wide: Option<&dyn FoldClass>, t: &Tree, past: Option<Past<'_>>, acc: Acc<'_>, home: Option<Acc<'_>>, hot: impl FnOnce(&mut FunctionBuilder<'_>, &mut Env, Acc<'_>)) {
    let Some(Past { at, v }) = past else { return hot(b, env, acc) };
    fires::fire("num.exact"); // fire signal: a tree over a datum's column has its exact road
    let mut cold = |b: &mut FunctionBuilder<'_>, env: &mut Env, acc: Acc<'_>| {
        b.switch_to(at);
        env.aside(|env| {
            let p = image(b, env, row, t, &v);
            term(b, env, a, wide, p, home.unwrap_or(acc));
        });
    };
    match acc {
        Acc::Slot { base, off, valid } => {
            hot(b, env, Acc::Slot { base, off, valid });
            let l_join = b.create_block(&[]);
            b.br(l_join, &[]);
            cold(b, env, Acc::Slot { base, off, valid });
            b.br(l_join, &[]);
            b.switch_to(l_join);
        }
        Acc::Regs(r) => {
            let types: PgVec<'_, Type> = r.iter().map(|&v| b.value_type(v)).collect_in(env.mcx);
            let mut own = mcx::to_vec_in(&r[..], env.mcx);
            hot(b, env, Acc::Regs(&mut *r));
            let l_join = b.create_block(&types[..]);
            b.br(l_join, r);
            cold(b, env, Acc::Regs(&mut own[..]));
            b.br(l_join, &own[..]);
            b.switch_to(l_join);
            r.copy_from_slice(b.block_params(l_join));
        }
    }
}

/// Image `p` (0: NULL) as the term of `a`, folded into `acc`.
fn term(b: &mut FunctionBuilder<'_>, env: &mut Env, a: &AggDecl<'_>, wide: Option<&dyn FoldClass>, p: Value, acc: Acc<'_>) {
    let out = b.declare_stack_slot(40, 8);
    let out = b.stack_addr(out);
    let sc = b.iconst(Type::I64, a.scale as i64);
    let form = b.iconst(Type::I64, wide.is_some() as i64 | ((a.dscale_slot != NONE) as i64) << 1);
    let sp = call(b, env, "num_exact::term", raw::term as *const () as usize, &[p, sc, form], Some(out));
    let ok = b.icmp(IntCond::Ne, p, env.zero);
    let w = [0, 1, 2, 3].map(|i| b.load(Type::I64, out, 8 * i));
    match wide {
        Some(class) => class.fold_wide(b, env, a, acc, &WideTerm { w, sp: Some(sp), ok }),
        None => {
            let ds = b.load(Type::I64, out, 32);
            crate::ops::agg::numeric::class_num::fold(b, env, a, acc, &Term { lo: w[0], hi: Some(w[1]), sp: Some(sp), ok, ds: Some(ds) }, None);
        }
    }
}

/// `t`'s image for the row, 0 for NULL; `v`: the row's value of it (a CASE's selectors, an integer's word).
fn image(b: &mut FunctionBuilder<'_>, env: &mut Env, row: &RowVals, t: &Tree, v: &Val<'_>) -> Value {
    crate::stack_check();
    let kids = &v.kids;
    let op = |b: &mut FunctionBuilder<'_>, env: &mut Env, op: u32, x: &Tree, y: &Tree| {
        let (x, y) = (image(b, env, row, x, &kids[0]), image(b, env, row, y, &kids[1]));
        node(b, env, op, x, y)
    };
    match t {
        Tree::Col { c, .. } => {
            let Some(cell) = row.col(*c) else { crate::refuse!(env.node, Reason::Bug { payload: "a numeric leaf the row does not carry" }) };
            let mut cx = env.lx(b, env.node);
            let (p, null) = crate::rep::datum(&mut cx, cell, &crate::step::expr::tf_datum(1700));
            env.memo = cx.memo;
            b.select(null, env.zero, p)
        }
        Tree::Int { .. } => {
            let hi = sext(b, v.lo);
            let p = word(b, env, v.lo, hi, 0);
            b.select(v.ok, p, env.zero)
        }
        Tree::Const { m, scale, .. } => constant(b, env, *m as i128, *scale),
        Tree::PastWord { m, scale, .. } => constant(b, env, m.expect("finite refused a constant past an i128"), *scale),
        Tree::Add(x, y) => op(b, env, F_NUMERIC_ADD, x, y),
        Tree::Sub(x, y) => op(b, env, F_NUMERIC_SUB, x, y),
        Tree::Mul(x, y) => op(b, env, F_NUMERIC_MUL, x, y),
        Tree::Div { x, k: (m, s), .. } => {
            let (x, k) = (image(b, env, row, x, &kids[0]), constant(b, env, *m as i128, *s as i16));
            node(b, env, gravity_decompose::catalog::numeric::F_NUMERIC_DIV, x, k)
        }
        Tree::Cast { x, typmod, .. } => {
            let (x, k, slot) = (image(b, env, row, x, &kids[0]), b.iconst(Type::I64, *typmod as i64), slot(b));
            call(b, env, "num_exact::cast", raw::cast as *const () as usize, &[x, k], Some(slot))
        }
        Tree::Case(c) => {
            let l_join = b.create_block(&[Type::I64]);
            let arms = c.arms.iter().zip(&v.sel).filter_map(|(a, s)| a.1.as_ref().map(|t| (t, *s)));
            for ((t, s), kid) in arms.zip(kids) {
                let (l_arm, l_next) = (b.create_block(&[]), b.create_block(&[]));
                b.cond_br(s, (l_arm, &[]), (l_next, &[]));
                b.switch_to(l_arm);
                let p = env.aside(|env| image(b, env, row, t, kid));
                b.br(l_join, &[p]);
                b.switch_to(l_next);
            }
            b.br(l_join, &[env.zero]);
            b.switch_to(l_join);
            b.block_params(l_join)[0]
        }
    }
}

fn node(b: &mut FunctionBuilder<'_>, env: &Env, op: u32, x: Value, y: Value) -> Value {
    let (op, slot) = (b.iconst(Type::I64, op as i64), slot(b));
    call(b, env, "num_exact::node", raw::node as *const () as usize, &[x, y, op], Some(slot))
}

fn constant(b: &mut FunctionBuilder<'_>, env: &Env, m: i128, scale: i16) -> Value {
    let (lo, hi) = (b.iconst(Type::I64, m as i64), b.iconst(Type::I64, (m >> 64) as i64));
    word(b, env, lo, hi, scale)
}

/// The image of the i128 `[lo, hi]` at `scale`.
fn word(b: &mut FunctionBuilder<'_>, env: &Env, lo: Value, hi: Value, scale: i16) -> Value {
    let (scale, slot) = (b.iconst(Type::I64, scale as i64), slot(b));
    call(b, env, "num_exact::word", raw::word as *const () as usize, &[lo, hi, scale], Some(slot))
}

/// An image's bytes (raw.rs `ROOM`).
fn slot(b: &mut FunctionBuilder<'_>) -> Value {
    let s = b.declare_stack_slot(raw::ROOM as u32, 8);
    b.stack_addr(s)
}

/// Host `h` over `args` and the memory at `out`; a negative answer is its stashed error, raised.
fn call(b: &mut FunctionBuilder<'_>, env: &Env, name: &'static str, h: usize, args: &[Value], out: Option<Value>) -> Value {
    let all: PgVec<'_, Value> = args.iter().copied().chain(out).collect_in(env.mcx);
    let types: PgVec<'_, Type> = all.iter().map(|&v| b.value_type(v)).collect_in(env.mcx);
    let h = b.declare_host_once(name, &types[..], Some(Type::I64), h, HostFlags { may_error: true, touches_memory: true, ..HostFlags::default() });
    let r = b.call_host(h, &all[..], Some(Type::I64)).expect("returns");
    let (bad, l_ok) = (b.icmp(IntCond::Slt, r, env.zero), b.create_block(&[]));
    let e = b.iconst(Type::I64, gravity_abi::status::raise::bit(gravity_abi::status::raise::HOST) as i64);
    b.cond_br(bad, (env.l_raise, &[e]), (l_ok, &[]));
    b.switch_to(l_ok);
    r
}

#[cfg(test)]
mod tests {
    use gravity_decompose::catalog::numeric::{div_scales, exact_reciprocal};
    use gravity_decompose::ops::shared::agg::fold_of;
    use gravity_decompose::ops::shared::agg_class::{Class, Mods, Split};
    use gravity_fn::agg_final::{SENT_HI, SP_NAN, SP_OVERFLOW};
    use gravity_program::{NumTypmod, Rep, Until};

    use super::*;
    use crate::cell::{At, Cell, CellHome, CellLife, Nullable, Row};
    use crate::face::kinds::KindId;
    use crate::ops::agg::numeric::strategies::memo_num::Memo;
    use crate::ops::agg::numeric::strategies::num_case::Case;
    use crate::ops::agg::numeric::strategies::num_tree::scale_of;

    /// One row's sum of `t` over the numeric datums `cols` (`None`: NULL): its words `[lo, hi, (dscale,) n]`, carried in
    /// registers, or `home`: the row's words where the exact road folds into the record's slot beside them.
    fn sum(t: &Tree<'_>, ds: bool, cols: &[Option<&str>], home: bool) -> Vec<i64> {
        let cx = mcx::MemoryContext::new("num.exact");
        let imgs: Vec<_> = cols.iter().map(|c| c.map(|t| adt_numeric::numeric_in(t, -1, None).unwrap().unwrap())).collect(); // alloc: Cold
        let (reg, trans, final_) = fold_of(Class::SumNum, 2114, false, true);
        let node = types_nodes::Node::mk(cx.mcx(), types_nodes::primnodes::Aggref { aggfnoid: 2114, aggtype: 1700, ..Default::default() }).unwrap();
        let coll = gravity_decompose::catalog::typefacts::KeyColl { oid: 0, bytes_eq: true, bytes_order: true };
        let mods = Mods { distinct: 0, order: 0, filter: false, direct: 0, split: Split::Simple, star: false };
        let a = AggDecl { aggno: 0, fnoid: 2114, reg, slot: 1, count_slot: NONE, home: NONE, final_, node, scale: scale_of(t), filter: None, class: Class::SumNum, trans, mods, coll, dscale_slot: if ds { 2 } else { NONE }, dscales: &[] };
        let mut slot = [0i64; 4];
        let at = slot.as_mut_ptr() as i64;
        let n = 3 + ds as usize;
        let mut one = |i: usize| {
            crate::frame::stop::tests::run1(&[], &mut |b, env| {
                let cell = Cell { rep: Rep::VarlenaPtr, typid: 1700, num: NumTypmod::NONE, life: CellLife { until: Until::Statement, home: CellHome::FrameSlot }, at: At::Value(0), null: Nullable::Maybe };
                let vals = imgs.iter().map(|x| {
                    let p = x.as_ref().map_or(0, |x| x.as_bytes().as_ptr() as i64);
                    (b.iconst(Type::I64, p), Some(b.bconst(p == 0)))
                }).collect_in(env.mcx);
                let cells = imgs.iter().map(|_| cell).collect_in(env.mcx);
                let row = RowVals { row: Row { cells }, vals, cols: (0..imgs.len() as u16).map(Some).collect_in(env.mcx), carry: crate::frame::row::Carry::new(env.zero, env.mcx), next: env.zero, at: env.zero };
                let mut memo = Memo::new(true, env.mcx);
                let class = crate::face::fold::class(&0, KindId::ClassNumPacked);
                let mut w = vec![env.zero; n]; // alloc: Program
                let p = b.iconst(Type::Ptr, at);
                let home = home.then_some(Acc::Slot { base: p, off: 0, valid: gravity_expr::emit::CellValid::Always });
                crate::ops::agg::numeric::strategies::num_keyed::fold_term(b, env, &row, &a, class, t, false, &mut memo, Acc::Regs(&mut w), home, None);
                w[i]
            })
        };
        (0..n).map(&mut one).collect() // alloc: Cold
    }

    /// Sums over numeric(8, 2) columns holding 99999999.25 and 99999999.75 (a user's cast function stored them) are
    /// PostgreSQL's: every node of the tree, a special beside such a value, a NULL one, and a term past the sum's range;
    /// a value within the typmod keeps the tree's words.
    #[test]
    fn a_tree_over_values_past_their_typmod_is_postgres_arithmetic() {
        let cx = mcx::MemoryContext::new("num.exact trees");
        let mx = cx.mcx();
        let bx = |t| mcx::box_in(t, mx);
        let col = |c| bx(Tree::Col { c, scale: 2, digits: 8 });
        let (n, m): (i128, i128) = (9_999_999_925, 9_999_999_975);
        let past = [Some("99999999.25"), Some("99999999.75")];
        let words = |v: i128| vec![v as i64, (v >> 64) as i64, 1];
        let k = |m, scale, digits| bx(Tree::Const { m, scale, digits });
        for (t, want) in [
            (Tree::Mul(col(1), col(2)), n * m),
            (Tree::Mul(col(1), bx(Tree::Sub(k(1, 0, 1), col(2)))), n * (100 - m)),
            (Tree::Add(col(1), col(2)), n + m),
            (Tree::Sub(k(0, 2, 1), col(1)), -n),
            (Tree::Mul(bx(Tree::Mul(col(1), col(1))), bx(Tree::Mul(col(2), k(-3, 0, 1)))), n * n * m * -3),
            (Tree::Cast { x: col(1), scale: 1, digits: 12, typmod: ((12 << 16) | 1) + 4 }, 999_999_993),
            (Tree::Add(bx(Tree::PastWord { m: Some(10i128.pow(30)), scale: 2, digits: 31 }), col(2)), 10i128.pow(30) + m),
        ] {
            assert_eq!(sum(&t, false, &past, false), words(want), "{want}");
            assert_eq!(sum(&t, false, &past, true), vec![0; 3], "{want}: into the record, the registers as they were");
        }
        let nm = Tree::Mul(col(1), col(2));
        assert_eq!(sum(&nm, false, &[Some("5.25"), Some("-3.50")], false), words(-183_750));
        assert_eq!(sum(&nm, false, &[past[0], Some("NaN")], false), vec![SP_NAN, SENT_HI, 1]);
        assert_eq!(sum(&nm, false, &[past[0], None], false), vec![0; 3]);
        assert_eq!(sum(&nm, false, &[Some("10000000000000000000000000.00"), Some("10000000000000000000000000.00")], false), vec![SP_OVERFLOW, SENT_HI, 1]);
        let first = Tree::Case(mcx::box_in(Case { arms: mcx::pg_vec![in mx; (None, Some(Tree::Col { c: 1, scale: 2, digits: 8 })), (None, Some(Tree::Col { c: 2, scale: 2, digits: 8 }))], scale: 2, digits: 8, mixed: false, coalesce: true }, mx));
        assert_eq!(sum(&first, false, &past, false), words(n));
        assert_eq!(sum(&first, false, &[None, past[1]], false), words(m));
        let (c, e) = exact_reciprocal(2, 0).unwrap();
        let half = Tree::Div { x: col(1), c, e: e as i16, k: (2, 0), scales: div_scales(2, 8, 2, 0).unwrap() };
        let img = |t: &str| adt_numeric::numeric_in(t, -1, None).unwrap().unwrap();
        let ds = adt_numeric::numeric_div_common(img("99999999.25").num(), img("2").num()).unwrap().num().dscale() as i64;
        assert_eq!(sum(&half, true, &past, false), vec![49_999_999_625, 0, ds, 1]);
    }
}
