use super::*;

/// What an arm's feed names as read once is read at every open by the pipeline that embeds the inner: the rows go after it.
pub(crate) fn read_by_owners(
    gx: &Gx<'_, '_>,
    arena: gravity_program::ArenaRef,
    at: &dyn Fn(usize) -> Option<usize>,
    pipelines: &mut [gravity_program::Pipeline],
    protos: &mut [Proto],
    node: i32,
) {
    use gravity_program::{lives::reads, LifeId};
    let ps = gx.pipelines();
    let unions: Vec<(usize, u8, Vec<usize>)> = (ps.len()..ps.end())
        .filter(|&ik| {
            matches!(
                ps[ik].ops.first(),
                Some(Op::Append(AppendDesc::Union { .. }))
            )
        })
        .filter_map(|ik| crate::pipes::inner_union(gx, ik))
        .collect(); // alloc: Program
    let owner = |mut k: usize| {
        while let Some(o) = ps.owner_of(k) {
            k = o;
        }
        at(k)
    };
    // an arm may embed another such inner
    loop {
        let missing = unions.iter().find_map(|(ik, slot, feeds)| {
            let q = owner(*ik)?;
            feeds
                .iter()
                .filter_map(|&f| at(f))
                .filter(|&f| f < q)
                .find_map(|f| {
                    let from = |s: u8| {
                        (0..f).rev().find(|&p| {
                            reads(pipelines, f, LifeId(p as u16))
                                && pipelines[p].produces() == Some(s)
                        })
                    };
                    pipelines[f]
                        .consumes
                        .iter()
                        .filter(|&s| s != slot)
                        .filter_map(|&s| Some((s, from(s)?)))
                        .find(|&(_, p)| !reads(pipelines, q, LifeId(p as u16)))
                })
                .map(|(s, p)| (q, s, p))
        });
        let Some((q, s, p)) = missing else { return };
        let mut slot = s;
        if (p + 1..=q).any(|m| pipelines[m].produces() == Some(s))
            || pipelines[q].consumes.contains(&s)
        {
            let used = |t: u8| {
                pipelines
                    .iter()
                    .any(|x| x.produces() == Some(t) || x.consumes.contains(&t))
            };
            let Some(to) = (0..=u8::MAX).find(|&t| !used(t)) else {
                crate::refuse!(
                    node,
                    Reason::Width {
                        needed: 257,
                        have: 256
                    }
                )
            };
            for a in gravity_program::protos::arms_of(pipelines, protos, p, s) {
                crate::frame::frame::rename_slot(arena, pipelines, protos, a, s, to);
            }
            slot = to;
        }
        let d = pipelines[q];
        pipelines[q] = if d.consumes_from.len() == d.consumes.len() {
            d.consuming_from_in(arena, slot, LifeId(p as u16))
        } else {
            d.consuming_in(arena, slot)
        };
    }
}

/// The site numbers of feed `kf`'s own make, held for the arm's first remake: with a second number of one (relation, index)
/// exec admit would pair a scan with another arm's source (D4062).
pub(super) fn hold_inners<'g>(
    px: &mut Px<'g, '_>,
    kf: usize,
) -> (PgVec<'g, (usize, usize)>, PgVec<'g, usize>) {
    let mcx = px.mcx();
    let n = px.gx.pipelines().len();
    let w = crate::rerun::inner_arms_index::entries(px.gx);
    let Some(own) = w.iter().position(|e| e.0 == kf) else {
        return (PgVec::new_in(mcx), PgVec::new_in(mcx));
    };
    let (mut held, mut fresh) = (PgVec::new_in(mcx), PgVec::new_in(mcx));
    for x in w[own + 1..].iter().take_while(|e| e.0 >= n).map(|e| e.0) {
        let Some(s) = px.pipeline_site(x) else {
            fresh.push_in(x);
            continue;
        };
        let ext = px.ext_mut::<NestExt>(Face::Nest);
        if !ext.arm_sites.contains(&x) && !ext.sites.iter().any(|h| h.0 == x) {
            ext.arm_sites.push(x); // alloc: Program
            ext.sites.push((x, s)); // alloc: Program
            held.push_in((x, s));
        }
    }
    (held, fresh)
}

/// Every held number was taken by its own inner's remake, else the arm refuses.
pub(super) fn took_inners<'g>(
    px: &mut Px<'g, '_>,
    (held, fresh): (PgVec<'g, (usize, usize)>, PgVec<'g, usize>),
    node: i32,
) {
    let ext = px.ext_mut::<NestExt>(Face::Nest);
    let left = ext.sites.iter().any(|h| held.contains(h));
    ext.sites.retain(|h| !held.contains(h));
    if left
        || held.iter().any(|&(x, s)| px.pipeline_site(x) != Some(s))
        || fresh.iter().any(|&x| px.pipeline_site(x).is_some())
    {
        shape(node, UNION_ARM_BEYOND_FORMS);
    }
}
