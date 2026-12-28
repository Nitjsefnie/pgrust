use super::*;

/// Bit `c` for each merge column that no arm of `m` leaves NULL.
pub(super) fn arms_never(gx: &crate::graph::Gx<'_, '_>, m: &Merge<'_>) -> u64 {
    let Some(stmt) = gx.graph.stmt else { return 0 };
    m.arms.iter().fold(!0, |mask, &q| {
        let ops = &gx.pipelines()[q].ops;
        let feed = ops
            .iter()
            .position(|op| matches!(op, Op::Append(AppendDesc::Feed { .. })))
            .unwrap_or(0);
        let own = ops[..feed].iter().rev().find_map(|op| {
            if let Op::Project(l) = op {
                Some(*l)
            } else {
                None
            }
        });
        mask & own.map_or(0, |l| {
            gravity_decompose::facts::notnull::columns(stmt, gx.facts, l)
        })
    })
}

/// The error a held Sort arm's fill met is raised where the merge pulls the arm, as in PostgreSQL.
pub(super) fn raise_held(b: &mut FunctionBuilder<'_>, env: &mut Env, i: u64) {
    let flags = HostFlags {
        may_error: true,
        ..HostFlags::default()
    };
    let h = b.declare_host_once(
        "m11_run_held",
        &[Type::Ptr, Type::I64],
        Some(Type::I64),
        gravity_abi::host_words!(m11_run_held(ctx, k)),
        flags,
    );
    let i = b.iconst(Type::I64, i as i64);
    let st = b
        .call_host(h, &[env.ctx, i], Some(Type::I64))
        .expect("m11_run_held returns its answer");
    let (held, l_raise, l_on) = (
        b.icmp(IntCond::Ne, st, env.zero),
        b.create_block(&[]),
        b.create_block(&[]),
    );
    b.cond_br(held, (l_raise, &[]), (l_on, &[]));
    b.switch_to(l_raise);
    b.mark_cold(l_raise);
    let e = b.iconst(Type::I64, raise::bit(raise::HOST) as i64);
    b.br(env.l_raise, &[e]);
    b.switch_to(l_on);
}
