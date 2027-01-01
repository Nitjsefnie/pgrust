//! When a data-modifying CTE may be pulled many rows at a time.
use gravity_decompose::effects::{Cx, Licence};
use gravity_decompose::ops::shared::modifytable::{TargetKind, WriteDesc};
use gravity_decompose::rerun::apart::writes_apart;
use gravity_decompose::Op;
use gravity_program::Cmd;

use super::drains;
use crate::frame::px::Px;
use crate::graph::Gx;

/// For writing CTE `k`: each write of the statement has a plain table of its own (`alone`).
pub(super) fn ahead(px: &Px<'_, '_>, k: usize) -> Option<Licence> {
    let gx = px.gx;
    if !drains(gx, k) {
        return None;
    }
    let mut seen = mcx::PgVec::new_in(gx.mcx);
    let apart = gx
        .pipelines()
        .iter()
        .flat_map(|p| p.ops.iter())
        .all(|o| match o {
            Op::Lock(_) => false,
            Op::Write(w) if w.cmd != Cmd::Select => alone(gx, w).is_some_and(|r| {
                let new = !seen.contains(&r);
                mcx::GrowIn::push_in(&mut seen, r);
                new
            }),
            _ => true,
        });
    let l = writes_apart(
        &Cx {
            stmt: gx.graph.stmt,
            cat: gx.facts,
            arena: px.arena,
        },
        apart,
    )
    .ok()?;
    fires::fire("lower.cte.writes");
    Some(l)
}

/// The one table write `w` changes, where a row of it runs no code but initdb's.
fn alone(gx: &Gx<'_, '_>, w: &WriteDesc<'_>) -> Option<u32> {
    let [t] = w.targets else { return None };
    let e = gx.facts.rel_ext(t.relid);
    let plain = e.known
        && !(e.has_triggers || e.checks || e.is_partition)
        && matches!(t.kind, TargetKind::Heap)
        && t.relid >= gravity_decompose::catalog::typefacts::FIRST_NORMAL_OID;
    let index = |i: &gravity_decompose::ops::shared::modifytable::IndexDesc| {
        i.known
            && gx.facts.index(i.indexid).is_some_and(|f| f.btree)
            && !(i.partial || i.expression || i.deferrable || i.exclusion)
            && gx.facts.index_opc(i.indexid).all()
    };
    (plain
        && w.merge.is_none()
        && w.on_conflict.is_none()
        && w.route.is_none()
        && w.checks.is_empty()
        && t.generated.is_empty()
        && t.indexes.iter().all(index))
    .then_some(t.relid)
}
