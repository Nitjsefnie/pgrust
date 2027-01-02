use super::*;
use crate::admit::entry::run::Serve;

/// Node `id`'s WAL: its writes' (`writes_pulled`), which can share pipelines with any node. `None`: its pipelines tell.
pub(super) fn written(
    mcx: mcx::Mcx<'_>,
    qd: &QueryDesc,
    r: &GravityReport,
    id: i32,
) -> Option<types_core::instrument::WalUsage> {
    use gravity_decompose::explain::{subtree, writes, writes_pulled};
    let (s, pstmt) = (qd.serve.as_ref()?, qd.plannedstmt());
    let all = scratch(writes(pstmt));
    if all.is_empty() {
        return None;
    }
    let cells = &s.a.program.instr;
    let start = |scan: i32| {
        r.pipelines
            .iter()
            .filter(|p| node_pipes(cells, scan).any(|k| k == p.id))
            .map(|p| p.at)
            .min()
            .unwrap_or(u64::MAX)
    };
    let mine = scratch(writes_pulled(mcx, pstmt, id, &start));
    if mine.is_empty()
        && !all.iter().any(|&w| subtree(mcx, pstmt, w).contains(&id))
        && root_id(pstmt) != Some(id)
    {
        return None;
    }
    // the program's own write has what the writes beside it leave
    let beside = |w: i32| {
        s.a.program.writes.iter().find(|x| x.node == w).map(|x| {
            s.writes
                .iter()
                .find(|u| u.0 == x.site)
                .map_or([0; 14], |u| u.1)
        })
    };
    let mut own = [0i64; 14];
    (own[10], own[11], own[12], own[13]) = (
        s.walusage.wal_records,
        s.walusage.wal_fpi,
        s.walusage.wal_bytes as i64,
        s.walusage.wal_buffers_full,
    );
    for u in s.writes.iter() {
        own.iter_mut().zip(u.1).for_each(|(a, b)| *a -= b);
    }
    let mut sum = [0i64; 14];
    for &w in mine.iter() {
        sum.iter_mut()
            .zip(beside(w).unwrap_or(own))
            .for_each(|(a, b)| *a += b);
    }
    Some(wal_usage(&sum))
}

/// `run` with an EXPLAIN ANALYZE's writes counted each on its own (`Serve::writes`).
pub(in crate::admit::entry) fn counting_writes<R>(
    serve: &mut Serve,
    run: impl FnOnce(&mut Serve) -> R,
) -> R {
    if serve.report.is_none() {
        return run(serve);
    }
    let watch = gravity_driver::hostimpl::dml::Watch::new(
        super::buffer_probe,
        core::mem::take(&mut serve.writes),
    );
    let r = run(serve);
    serve.writes = watch.done();
    r
}
