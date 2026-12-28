use super::*;

/// Whether JSON collect `r` parses a json argument's text again per row, where a `\u0000` escape raises: jsonb_agg does.
pub(crate) fn json_reparsed(r: &Aggref<'_>) -> bool {
    r.aggtype != types_core::JSONOID
}

/// Whether a value of type `t` holds json text at any depth; a type the catalog cannot read counts as one.
pub(crate) fn json_text(c: &dyn Catalog<'_>, t: u32) -> bool {
    json_text_in(c, t, 0)
}

fn json_text_in(c: &dyn Catalog<'_>, t: u32, depth: u8) -> bool {
    crate::stack_check();
    let Some((b, f)) = c
        .base_type(t, &mut -1)
        .ok()
        .and_then(|b| Some((b, c.type_facts(b).ok()?)))
        .filter(|_| depth < 8)
    else {
        return true;
    };
    let field = |a: i16| {
        c.support(Support::Field { typid: b, attno: a })
            .map_or(true, |ft| ft != 0 && json_text_in(c, ft, depth + 1))
    };
    match f.typtype as u8 {
        _ if b == types_core::JSONOID => true,
        _ if f.elem != 0 => json_text_in(c, f.elem, depth + 1),
        b'c' => c
            .support(Support::Natts(b))
            .map_or(true, |n| (1..=n.min(1600) as i16).any(field)),
        _ => false,
    }
}

/// Whether group `g` feeds its presorted aggregates row by row in PostgreSQL's order: (a) from the Sort under its Agg,
/// (b) where all rows of a group tie on the ORDER BY, (c) from an ordered index scan. Each must be `still`: it then runs
/// unseen in groups PostgreSQL never reaches.
pub(crate) fn ordered_fed(
    gx: &Gx<'_, '_>,
    g: &gravity_decompose::ops::shared::agg::GroupDecl<'_>,
    still: &dyn Fn(&gravity_decompose::ops::shared::agg::AggDecl<'_>) -> bool,
) -> bool {
    use gravity_decompose::ops::shared::agg::{AggDecl, GroupForm};
    use gravity_decompose::ops::shared::agg_class::{Class, Collect};
    let presorted = |d: &&AggDecl<'_>| {
        crate::ops::shared::agg::sort_cols(d) && d.node.as_aggref().is_some_and(|r| r.aggpresorted)
    };
    let form = matches!(g.form, GroupForm::Plain | GroupForm::Sorted)
        && g.set.is_none()
        && g.two_pass.is_none()
        && g.hints.iter().all(Option::is_none);
    let in_order = crate::ops::group::regroup::fed_in_order(gx.graph, g)
        || form && crate::ops::agg::trans::hosted::scan_order(gx, g);
    let once = g.form == GroupForm::Plain
        && in_order
        && !gx
            .pipelines()
            .iter()
            .any(|p| crate::frame::iface::holds_limit(&p.ops));
    let rides = |d: &AggDecl<'_>| {
        still(d)
            || once
                && matches!(
                    d.class,
                    Class::SumF32
                        | Class::SumF64
                        | Class::AvgF64
                        | Class::Collect(Collect::ArrayOfArrays)
                )
    };
    let mut fed = g.aggs.iter().filter(presorted).peekable();
    fed.peek().is_some()
        && g.aggs.iter().filter(presorted).all(rides)
        && (in_order || form && fed.all(|d| on_keys(gx.facts, g, d)))
}

/// The same though their transitions act or raise: over a full Sort's drain, with no Limit.
pub(crate) fn ordered_fed_acting(
    gx: &Gx<'_, '_>,
    g: &gravity_decompose::ops::shared::agg::GroupDecl<'_>,
) -> bool {
    use gravity_decompose::ops::shared::agg::{AggDecl, GroupForm};
    let calm = |n: Node<'_>| raise_free(gx, n) && !user_or_volatile(gx, n) && !user_typed(gx, n);
    let fed = |d: &AggDecl<'_>| {
        d.mods.distinct == 0
            && crate::ops::shared::agg::sort_cols(d)
            && d.node.as_aggref().is_some_and(|r| r.aggpresorted)
    };
    let junk = |d: &AggDecl<'_>| {
        d.node.as_aggref().is_some_and(|r| {
            r.args
                .iter()
                .filter_map(|t| t.as_target_entry())
                .filter(|t| t.resjunk)
                .all(|t| calm(t.expr))
        })
    };
    let (ps, k) = (gx.pipelines(), g.producer.0 as usize);
    let stream = gx.streams().position(|s| core::ptr::eq(s, g));
    let form = matches!(g.form, GroupForm::Plain | GroupForm::Sorted)
        && g.set.is_none()
        && g.two_pass.is_none()
        && g.hints.iter().all(Option::is_none);
    // every row of a group ties, so any order is a tie order
    let ties = form
        && g.aggs
            .iter()
            .filter(|d| fed(d))
            .all(|d| on_keys(gx.facts, g, d) || const_order(d));
    let cte = || match ps.get(k).map(|p| &p.source) {
        Some(gravity_decompose::Source::Breaker { slot }) => {
            gx.life_of(k, *slot).map(|l| l.0 as usize).is_some_and(|o| {
                o < gx.graph.pipelines.len()
                    && gx.spool_kind(o) == crate::face::kinds::KindId::NestCte
                    && crate::ops::group::presorted::sorted_fill(gx.graph, o)
            })
        }
        _ => false,
    };
    let once = form
        && (crate::ops::group::presorted::full_feed(gx.graph, g) || ties || cte())
        && !ps.iter().any(|p| crate::frame::iface::holds_limit(&p.ops));
    let upto = |p: &gravity_decompose::PipelineNode<'_>| {
        stream
            .and_then(|i| {
                p.ops
                    .iter()
                    .position(|o| matches!(o, Op::GroupRun(r) if *r as usize == i))
            })
            .unwrap_or(p.ops.len())
    };
    let srf = |d: &gravity_decompose::ops::shared::srf::SrfDesc<'_>| {
        matches!(
            d.place,
            gravity_decompose::ops::shared::srf::SrfPlace::From { .. }
        ) && d.functions.iter().all(|f| calm(f.node))
            && d.tlist.iter().all(calm)
    };
    let ops = ps.get(k).is_some_and(|p| {
        p.ops[..upto(p)].iter().all(|o| match o {
            Op::Project(l) => l.iter().all(calm),
            Op::Filter(_) => true,
            Op::Srf(d) => ties && srf(d),
            _ => false,
        })
    });
    let held = g.form == GroupForm::Plain || stream.is_some();
    // PostgreSQL sorts this one itself, so its arguments must call nothing that acts
    let still = |n: Node<'_>| {
        !user_or_volatile(gx, n) && !user_typed(gx, n) && !gravity_decompose::expr::has_subplan(n)
    };
    let own = |d: &AggDecl<'_>| {
        !fed(d)
            && d.node.as_aggref().is_some_and(|r| {
                r.args.iter().chain(r.aggdirectargs.iter()).all(still)
                    && r.aggfilter.is_none_or(still)
            })
    };
    once && ops
        && held
        && g.aggs.iter().any(fed)
        && g.aggs
            .iter()
            .filter(|d| crate::ops::shared::agg::sorted(d))
            .all(|d| fed(d) && junk(d) || own(d))
}
