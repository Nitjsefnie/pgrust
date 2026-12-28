//! The host sites a pool worker cannot run.
use super::*;

/// The first hosted site a pool thread cannot run: it reads the backend's catalog or session, or is not parallel safe.
pub fn pool_unsafe_site(
    c: &Compiled<'_>,
    parallel: &mut dyn FnMut(Oid) -> Option<u8>,
) -> Option<HostCall> {
    c.prog
        .sites
        .iter()
        .filter(|s| !gravity_expr::emit::prim::is_prim(&c.prog, s, false))
        .find(|s| {
            !pool_runs(c, s)
                || gravity_decompose::effects::user_code(s.funcid)
                || (s.funcid != 0 && parallel(s.funcid) != Some(b's'))
        })
        .map(hostcall::of)
        .or_else(|| {
            (gravity_expr::emit::scalar::row_tests(&c.prog) > 0).then_some(HostCall {
                oid: 0,
                name: "row null test",
                tier: gravity_fn::Tier::C,
                reason: "a row-valued IS [NOT] NULL (the rowtype from the backend's typcache)",
            })
        })
        .or_else(|| {
            (gravity_expr::emit::scalar::row_converts(&c.prog) > 0).then_some(HostCall {
                oid: 0,
                name: "row convert",
                tier: gravity_fn::Tier::C,
                reason: "a ConvertRowtypeExpr (both rowtypes re-read from the backend's typcache)",
            })
        })
}

/// A shim, a builtin the pool admits, or an audited catalog body whose types the leader can image for the claim.
fn pool_runs(c: &Compiled<'_>, s: &gravity_expr::nodes::func::Call) -> bool {
    match s.how {
        How::Shim { .. } => true,
        How::Fmgr(ix) => {
            gravity_fn::session::pool_hosted(s.funcid) || catalog_site(c, s, ix as usize).is_some()
        }
        How::Island { .. } => false,
    }
}

/// What an audited site reaches when all of it resolves on the leader; else the site stays serial.
pub(super) fn catalog_site(
    c: &Compiled<'_>,
    s: &gravity_expr::nodes::func::Call,
    ix: usize,
) -> Option<gravity_fn::pool_catalog::SiteReach> {
    if !gravity_fn::pool_catalog::audited(s.funcid) {
        return None;
    }
    let f = c.state.call_facts.get(ix)?;
    let mut reach = gravity_fn::pool_catalog::SiteReach::of_types(
        f.argtypes.iter().copied().chain([f.rettype]),
    )?;
    if gravity_fn::pool_catalog::converts(s.funcid) {
        let kids = c
            .prog
            .kids
            .get(s.args.start as usize..(s.args.start + s.args.len) as usize)?;
        let mut encs = [0i32; 2];
        let names = kids.get(1..)?;
        if names.is_empty() || names.len() > encs.len() {
            return None;
        }
        for (k, e) in names.iter().zip(encs.iter_mut()) {
            match c.prog.nodes.get(k.0 as usize)? {
                gravity_expr::nodes::ExprNode::Const(k) if !k.is_null() && k.typ == NAMEOID => {
                    *e = gravity_fn::pool_catalog::name_encoding(k.read().value.as_usize())
                }
                _ => return None,
            }
        }
        if let Some(p) = gravity_fn::pool_catalog::convert_pair(s.funcid, &encs[..names.len()]) {
            reach.push_conv(p);
        }
    }
    matches!(
        gravity_fn::pool_catalog::StatementCatalog::build_site(&reach),
        Ok(Some(_))
    )
    .then_some(reach)
}

/// What the program's catalog-armed sites reach, which exec resolves on the leader for the run.
pub fn catalog_reach(owner: &dyn Any) -> Option<&gravity_fn::pool_catalog::Reach<'static>> {
    owner.downcast_ref::<Owner>().map(|o| &o.hold.catalog)
}

/// Whether a set function keeps pipeline `k` on the leader, whose slot bank holds its per-open context.
pub fn srf_serial(px: &crate::frame::px::Px<'_, '_>, k: usize) -> bool {
    let road = px.strategies.has(crate::face::strategy::SRF_PARALLEL)
        && crate::face::source::on(crate::admit::refusal::Variant::Strategy(
            crate::face::strategy::SRF_PARALLEL,
        ));
    let facts = px.gx.facts;
    let pool_safe = |f: &gravity_decompose::ops::shared::srf::SrfFn<'_>| {
        matches!(
            f.kind,
            gravity_decompose::ops::shared::srf::SrfKind::SeriesInt { .. }
        ) && crate::effects::visible::core_face::pool_safe(facts, f.funcid)
    };
    px.gx.pipelines()[k].ops.iter().any(|op| matches!(op, gravity_decompose::Op::Srf(d) if !road || !d.functions.iter().all(pool_safe)))
}

pub fn hosted_serial(
    px: &crate::frame::px::Px<'_, '_>,
    k: usize,
) -> Option<gravity_program::Reason> {
    let catalog = px.gx.catalog;
    let pool_safe = !px.hosted_unsafe(&|c| {
        c.host_calls() > 0
            && pool_unsafe_site(c, &mut |f| catalog.func(f).ok().and_then(|x| x.parallel)).is_some()
    });
    gravity_program::step_serial(&gravity_program::StepShape::HostedCall { pool_safe })
        .or_else(|| srf_serial(px, k).then_some(gravity_program::Reason::Host))
}

pub fn pool_serial(
    exs: &[&mut Ex<'_>],
    codes: &[CodeCol],
    parallel: &mut dyn FnMut(Oid) -> Option<u8>,
    scratch: Mcx<'_>,
) -> bool {
    exs.iter().any(|e| {
        e.c.host_calls() > 0
            && !e.c.percode_whole(codes, scratch)
            && pool_unsafe_site(&e.c, parallel).is_some()
    })
}
