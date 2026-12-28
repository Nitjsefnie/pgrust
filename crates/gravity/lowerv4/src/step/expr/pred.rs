//! A predicate's value and its raise.
use super::*;

/// The raise word is not yet taken.
pub(super) fn value3(
    b: &mut FunctionBuilder<'_>,
    env: &mut Env,
    node: i32,
    row: &RowVals,
    id: ExId,
) -> [Value; 3] {
    emit3(b, env, node, row, id, |c, b, refs| {
        c.emit(b, refs).map(|l| [l.value, l.valid, l.err])
    })
}

/// True only when true and not NULL.
pub(crate) fn pred(
    b: &mut FunctionBuilder<'_>,
    env: &mut Env,
    node: i32,
    row: &RowVals,
    id: ExId,
) -> Value {
    let [cond, valid, err] = emit3(b, env, node, row, id, |c, b, refs| {
        c.emit_pred(b, refs).map(|p| [p.cond, p.valid, p.err])
    });
    raise_if(b, env, row, err);
    b.int_bin(IntBinOp::And, cond, valid)
}

/// `pred` without the raise.
pub(crate) fn pred_err(
    b: &mut FunctionBuilder<'_>,
    env: &mut Env,
    node: i32,
    row: &RowVals,
    id: ExId,
) -> (Value, Value) {
    let [cond, valid, err] = emit3(b, env, node, row, id, |c, b, refs| {
        c.emit_pred(b, refs).map(|p| [p.cond, p.valid, p.err])
    });
    (b.int_bin(IntBinOp::And, cond, valid), err)
}

/// Leaves by the row's raise block, or the function's outside a row loop.
pub(crate) fn raise_if(b: &mut FunctionBuilder<'_>, env: &Env, row: &RowVals, err: Value) {
    if b.const_of(err).is_some_and(|(_, c)| c == 0) {
        return;
    }
    let raised = b.icmp(IntCond::Ne, err, env.zero);
    let l_ok = b.create_block(&[]);
    match env.l_raise_row {
        Some(l) => b.cond_br(raised, (l, &[err, row.carry.out, row.next]), (l_ok, &[])),
        None => b.cond_br(raised, (env.l_raise, &[err]), (l_ok, &[])),
    }
    b.switch_to(l_ok);
}
