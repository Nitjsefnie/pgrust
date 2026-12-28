//! Nested loops whose inner side a recheck opens over a COPY mark's stored row.
use super::*;

/// The inner of `k`'s own nest that runs COPY mark `m`'s scan, for a write (PostgreSQL's EvalPlanQual hands that scan the stored row).
pub fn nest_copy(gx: &Gx<'_, '_>, k: usize, m: &RowMark) -> Option<usize> {
    let ps = gx.pipelines();
    let r = gx.graph.record_rows.iter().find(|r| r.scanrelid == m.rti);
    let inners = ps.inners();
    let values = |i: usize| matches!(inners[i].1.source, Source::Values { scanrelid, .. } if u32::from(scanrelid) == m.rti);
    let i = (0..inners.len()).find(|&i| {
        r.is_some_and(|r| crate::rerun::epq::copy_row::boundary(gx, ps.len() + i, r).is_some())
            || values(i)
    })?;
    let (q, j) = inners[i].0;
    let planned = r.is_some_and(|r| r.node_id >= 0);
    let nest = if values(i) {
        nest_values(&ps[q].ops[j])
    } else {
        planned && nest_joins(&ps[q].ops[j]) || nest_copy_scan(&ps[q].ops[j])
    };
    // D3705: the ops below an UPDATE's or DELETE's own COPY entry, which the recheck enters past
    let entry = ps[k]
        .ops
        .iter()
        .find_map(|o| match o {
            Op::Write(w)
                if matches!(
                    w.cmd,
                    gravity_program::Cmd::Update | gravity_program::Cmd::Delete
                ) =>
            {
                Some(crate::ops::modifytable::merge::admit::own_entry(gx, k, w))
            }
            _ => None,
        })
        .filter(|&e| e <= j)
        .unwrap_or(0);
    let ok = m.mark == RowMarkType::ROW_MARK_COPY
        && q == k
        && nest
        && ps[q].ops[..j].iter().enumerate().all(|(i, o)| {
            one_row(o) || i < entry && crate::ops::modifytable::merge::admit::subquery_own(o)
        });
    ok.then_some(ps.len() + i)
}

/// The same in a producer that lock `k`'s recheck reruns (D3592).
pub(super) fn producer_copy(gx: &Gx<'_, '_>, k: usize, m: &RowMark) -> Option<usize> {
    let ps = gx.pipelines();
    let inners = ps.inners();
    (0..inners.len()).find_map(|i| {
        let (q, j) = inners[i].0;
        let quiet = q < k
            && ps[q].desc.produces().is_some()
            && ps[q].ops[..j].iter().all(one_row)
            && !ps[q]
                .ops
                .iter()
                .any(|o| matches!(o, Op::Write(_) | Op::Lock(_)));
        let at = crate::ops::lockrows::plan::Census(gx).inner_index(i);
        (quiet && crate::rerun::epq::ref_copy::inner(gx, q, j, m).is_some_and(|(x, _, _)| x == at))
            .then_some(at)
    })
}

/// `nest_copy` of a row lock, over a VALUES list alone (D3287).
pub(super) fn lock_values(gx: &Gx<'_, '_>, k: usize, m: &RowMark) -> Option<usize> {
    let ps = gx.pipelines();
    if !ps[k].ops.iter().any(|o| matches!(o, Op::Lock(_))) {
        return None;
    }
    let i = nest_copy(gx, k, m)?;
    let inners = ps.inners();
    matches!(inners.get(i - ps.len()).map(|x| &x.1.source), Some(Source::Values { scanrelid, .. }) if u32::from(*scanrelid) == m.rti).then_some(i)
}

/// A row lock's nest, INNER or LEFT, over a subquery kept apart: without the stored row its scan would open at an empty position.
pub(super) fn lock_copy(gx: &Gx<'_, '_>, k: usize, m: &RowMark) -> Option<usize> {
    let ps = gx.pipelines();
    if m.mark != RowMarkType::ROW_MARK_COPY || !ps[k].ops.iter().any(|o| matches!(o, Op::Lock(_))) {
        return None;
    }
    let r = gx
        .graph
        .record_rows
        .iter()
        .find(|r| r.scanrelid == m.rti && r.node_id >= 0)?;
    ps.inners().iter().enumerate().find_map(|(i, x)| {
        let (q, j) = x.0;
        let nest = q == k
            && (nest_joins(&ps[k].ops[j]) || nest_left_joins(&ps[k].ops[j]))
            && ps[k].ops[..j]
                .iter()
                .all(|o| one_row(o) || nest_left_joins(o));
        (nest && crate::rerun::epq::copy_row::boundary(gx, ps.len() + i, r).is_some())
            .then_some(ps.len() + i)
    })
}

/// Whether `o` is a nest `lock_values` takes.
pub(crate) fn lock_values_nest(gx: &Gx<'_, '_>, k: usize, o: &Op<'_>, marks: &[RowMark]) -> bool {
    let Op::Join(JoinDesc::Nest { inner, .. }) = o else {
        return false;
    };
    let Source::Values { scanrelid, .. } = inner.source else {
        return false;
    };
    nest_values(o)
        && marks.iter().any(|m| {
            m.rti == u32::from(scanrelid)
                && m.mark == RowMarkType::ROW_MARK_COPY
                && lock_values(gx, k, m).is_some()
        })
}

/// An INNER nest over the quiet spool of a marked VALUES scan, which the recheck fills again (D3656).
pub(crate) fn lock_values_spool(gx: &Gx<'_, '_>, k: usize, o: &Op<'_>, marks: &[RowMark]) -> bool {
    let Op::Join(JoinDesc::Nest {
        jointype: JoinType::JOIN_INNER,
        inner,
        params,
        ..
    }) = o
    else {
        return false;
    };
    let Source::Breaker { slot } = inner.source else {
        return false;
    };
    let Some(fill) = gx.life_of(k, slot).map(|l| l.0 as usize) else {
        return false;
    };
    let copy = matches!(gx.pipelines()[fill].source, Source::Values { scanrelid, .. } if marks.iter().any(|m| m.mark == RowMarkType::ROW_MARK_COPY && m.rti == u32::from(scanrelid)));
    params.is_nil()
        && inner
            .ops
            .iter()
            .all(|o| matches!(o, Op::Filter(_) | Op::Project(_)))
        && copy
        && crate::effects::visible::material::quiet(gx, fill)
}

/// An INNER nest over a VALUES scan.
pub fn nest_values(o: &Op<'_>) -> bool {
    matches!(o, Op::Join(JoinDesc::Nest { jointype: JoinType::JOIN_INNER, inner, .. }) if matches!(inner.source, Source::Values { .. }) && inner.ops.iter().all(|o| matches!(o, Op::Filter(_) | Op::Project(_))))
}

/// An INNER nest over a function's or a CTE's rows.
pub fn nest_copy_scan(o: &Op<'_>) -> bool {
    let Op::Join(JoinDesc::Nest {
        jointype: JoinType::JOIN_INNER,
        inner,
        ..
    }) = o
    else {
        return false;
    };
    let simple = |ops: &[Op<'_>]| {
        ops.iter()
            .all(|o| matches!(o, Op::Filter(_) | Op::Project(_)))
    };
    match (&inner.source, inner.ops.split_first()) {
        (Source::Const, Some((Op::Srf(d), rest))) => {
            matches!(d.place, SrfPlace::From { .. }) && simple(rest)
        }
        (Source::Breaker { .. }, _) => simple(&inner.ops),
        _ => false,
    }
}

/// Whether nest `o` takes its inner's copy entry (rerun/inner.rs).
pub(crate) fn enters_copy(gx: &Gx<'_, '_>, k: usize, o: &Op<'_>) -> bool {
    nest_joins(o)
        || nest_left_joins(o)
            && k < gx.pipelines().len()
            && gx.pipelines()[k]
                .ops
                .iter()
                .any(|x| matches!(x, Op::Lock(_)))
}
