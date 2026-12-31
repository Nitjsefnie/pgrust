//! The figures no compiled statement has: per-worker ones, a foreign table's.

use super::*;

pub(crate) fn query_desc_worker_instrument(
    h: QueryDescHandle,
    _id: i32,
) -> Option<Vec<Instrumentation>> {
    route(h, |_| None)
}

/// HashAgg's Worker N lines: an entry has no workers.
pub(crate) fn query_desc_worker_agg_instrument(
    h: QueryDescHandle,
    _id: i32,
) -> Option<Vec<(i32, AggregateInstrumentation)>> {
    route(h, |_| None)
}

/// The rows a foreign INSERT sends at once (EXPLAIN ANALYZE's Batch Size).
pub(crate) fn query_desc_fdw_batch_size(h: QueryDescHandle, rti: u32) -> Option<i32> {
    either(h, |rows| rows.batch_size(rti), |_| None)
}

pub(crate) fn query_desc_worker_sort_instrument(
    h: QueryDescHandle,
    _id: i32,
) -> Option<Vec<(i32, TuplesortInstrumentation)>> {
    route(h, |_| None)
}

pub(crate) fn query_desc_worker_bitmap_instrument(
    h: QueryDescHandle,
    _id: i32,
) -> Option<Vec<(i32, BitmapHeapScanInstrumentation)>> {
    route(h, |_| None)
}

pub(crate) fn query_desc_worker_memoize_instrument(
    h: QueryDescHandle,
    _id: i32,
) -> Option<Vec<(i32, MemoizeInstrumentation)>> {
    route(h, |_| None)
}

pub(crate) fn query_desc_worker_incsort_instrument(
    h: QueryDescHandle,
    _id: i32,
) -> Option<Vec<(i32, IncrementalSortInfo)>> {
    route(h, |_| None)
}

pub(crate) fn query_desc_foreign_explain(
    h: QueryDescHandle,
    id: i32,
    flags: types_nodes::FdwExplainFlags,
    emit: &mut dyn FnMut(&str, types_nodes::FdwExplainProp<'_>) -> PgResult<()>,
) -> PgResult<()> {
    route(h, |qd| match qd.rows.as_mut() {
        Some(rows) => rows.foreign_explain(id, flags, emit),
        None => Ok(()),
    })
}

pub(crate) fn cursor_capture_current(
    h: QueryDescHandle,
) -> PgResult<Option<(types_core::Oid, u64)>> {
    route(h, |_| Ok(None))
}
