//! The pipelines and values a merge join leaves to a later set.
use super::*;

/// RIGHT / RIGHT ANTI over a quiet outer: PostgreSQL reads the whole inner first, so no LIMIT may end it before.
pub(crate) fn fills(
    gx: &Gx<'_, '_>,
    (k, j): (usize, usize),
    jt: JoinType,
    (before, all): (&[usize], &[usize]),
) -> bool {
    let ops = &gx.pipelines()[k].ops[..j];
    let arms = crate::ops::mergejoin::lazy_outer::arms(gx, before)
        || crate::ops::mergejoin::lazy_outer::arms(gx, all)
        || ops.iter().any(|op| matches!(op, Op::Append(_)));
    matches!(jt, JoinType::JOIN_RIGHT | JoinType::JOIN_RIGHT_ANTI)
        && !arms
        && ops.iter().all(|op| {
            matches!(
                op,
                Op::Filter(_) | Op::Project(_) | Op::Join(JoinDesc::Nest { .. })
            ) || crate::frame::iface::limit_bounds(op)
                .is_some_and(|(count, _)| matches!(count, Bound::All))
        })
        && crate::ops::mergejoin::lazy_outer::reached(gx, k, j + 1)
}

pub(crate) fn later_set(b: &mut FunctionBuilder<'_>, env: &Env) -> Option<Value> {
    let mut set = None;
    for &(_, o) in env
        .expands
        .iter()
        .filter(|e| env.step.is_some_and(|j| e.0 > j))
    {
        let w = env.load_word(b, o);
        set = Some(set.map_or(w, |a| b.int_bin(IntBinOp::Or, a, w)));
    }
    Some(b.icmp(IntCond::Ne, set?, env.zero))
}

/// Three ways by a verdict or a compare with 0.
pub(crate) fn three(
    b: &mut FunctionBuilder<'_>,
    v: Value,
    (a, n, e): (Block, Block, Block),
    cmp: bool,
    cp: &[Value],
) {
    let z = b.iconst(Type::I64, MATCHABLE); // 0: also a compare's tie
    let first = b.icmp(IntCond::Eq, v, z);
    let l_rest = b.create_block(&[]);
    b.cond_br(first, (a, cp), (l_rest, &[]));
    b.switch_to(l_rest);
    let second = match cmp {
        true => b.icmp(IntCond::Slt, v, z),
        false => {
            let nm = b.iconst(Type::I64, NONMATCHABLE);
            b.icmp(IntCond::Eq, v, nm)
        }
    };
    b.cond_br(second, (n, cp), (e, cp));
}
