//! The read-only views of a query desc that the executor's seams hand out.

use super::*;

/// D3198: the hook view of a desc; its parallel workers as `executor_end` reports them (those its Gathers planned, those
/// its run's sections ran).
pub(super) fn with_hook_qd(h: QueryDescHandle, f: &mut dyn FnMut(&mut es::HookQd<'_>)) {
    route(h, |qd| {
        let (to_launch, launched) = match qd.serve.as_ref().filter(|s| s.done) {
            Some(s) => (
                gravity_decompose::explain::gather_workers(qd.plannedstmt()),
                i64::from(s.workers),
            ),
            None => (0, 0),
        };
        let (plannedstmt, source_text, params) = (qd.plannedstmt(), qd.source_text(), qd.params);
        f(&mut es::HookQd {
            plannedstmt,
            source_text,
            params,
            instrument_options: &mut qd.instrument_options,
            totaltime: &mut qd.totaltime,
            total_processed: qd.total_processed,
            parallel_workers_to_launch: i32::try_from(to_launch).unwrap_or(i32::MAX),
            parallel_workers_launched: i32::try_from(launched).unwrap_or(i32::MAX),
            explain_only: qd.eflags & EXEC_FLAG_EXPLAIN_ONLY != 0,
        });
    })
}

pub(super) fn query_desc_es_processed(h: QueryDescHandle) -> u64 {
    route(h, processed)
}

/// C's es_processed: the rows of the last run.
pub(super) fn processed(qd: &mut QueryDesc) -> u64 {
    match qd.rows.as_mut() {
        Some(rows) => rows.processed(),
        None => qd.serve.as_ref().map_or(0, |s| s.es_processed),
    }
}

pub(super) fn query_desc_snapshot(h: QueryDescHandle) -> Option<Snapshot> {
    route(h, |qd| qd.snapshot.clone())
}

pub(super) fn query_desc_result_tupdesc(h: QueryDescHandle) -> Option<Rc<TupleDescData<'static>>> {
    route(h, |qd| match qd.rows.as_ref() {
        Some(rows) => Some(rows.tup_desc().clone()),
        None => qd.serve.as_ref().and_then(|s| s.tupdesc.clone()),
    })
}

pub(super) fn query_desc_operation(h: QueryDescHandle) -> CmdType {
    route(h, |qd| qd.plannedstmt().commandType)
}
