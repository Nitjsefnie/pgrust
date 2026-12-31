//! The statements the lowering refuses, by rows (rowexec).

use super::*;
use crate::ops::modifytable::after_query;

/// Whether a refused `pstmt` runs by rows.
pub fn takes(pstmt: &PlannedStmt<'_>) -> bool {
    rowexec::runs(pstmt) && !xact::IsInParallelMode()
}

/// Whether the desc, whose start or first run was refused by `e`, starts by rows.
pub(super) fn falls(qd: &QueryDesc, eflags: i32, e: &types_error::PgError) -> bool {
    crate::runner::walled(e) && may(qd, eflags)
}

pub(super) fn may(qd: &QueryDesc, eflags: i32) -> bool {
    // an EXPLAIN that runs nothing asks for no more than its start, with its parameters unbound or not
    let eflags = match eflags & EXEC_FLAG_EXPLAIN_ONLY {
        0 => eflags,
        _ => eflags & !EXEC_FLAG_EXPLAIN_GENERIC,
    };
    let command = qd.plannedstmt().commandType;
    refusal(command, eflags, qd.snapshot.is_some(), false).is_none() && takes(qd.plannedstmt())
}

/// Whether a run of `a` ends at a changed row (`WritePlan::unrechecked`) that READ COMMITTED reads again.
pub fn rechecks(a: &crate::Admitted) -> bool {
    let arms = a.graph.iter().flat_map(|g| g.arms.iter());
    let mut programs = core::iter::once(&a.program).chain(arms.map(|x| &x.program));
    programs.any(|p| p.write.unrechecked) && !xact::IsolationUsesXactSnapshot()
}

/// The compiled start's answer `r`, or the start by rows a refusal or `rechecks` asks for.
pub(super) fn started(qd: &mut QueryDesc, eflags: i32, r: PgResult<()>) -> PgResult<()> {
    let turns = match &r {
        Err(e) => falls(qd, eflags, e),
        Ok(()) => qd.serve.as_ref().is_some_and(|s| rechecks(&s.a)) && may(qd, eflags),
    };
    if turns {
        start(qd, eflags)
    } else {
        r
    }
}

/// The desc started by rows, rid of what a refused start left.
pub(super) fn start(qd: &mut QueryDesc, eflags: i32) -> PgResult<()> {
    run::close(qd, false)?;
    if let Some(serve) = qd.serve.take() {
        // the bracket the served start opened (`after_query::begin`): the rows' start opens its own
        if qd.eflags & EXEC_FLAG_SKIP_TRIGGERS == 0 {
            after_query::abandon(serve.cmd)?;
        }
        if let Some(t) = qd.trig_level.take() {
            trigger::instr::take(t);
        }
        keyed::release(serve.home, serve.key, qd.cplan, qd.plannedstmt(), serve.a);
    }
    let pstmt = qd.plannedstmt();
    if eflags & (EXEC_FLAG_EXPLAIN_ONLY | EXEC_FLAG_EXPLAIN_GENERIC) == EXEC_FLAG_EXPLAIN_ONLY {
        let initial = crate::ops::append::prune::initial_results(pstmt, qd.params)?;
        qd.prune = Some(Box::new(initial)); // alloc: Cold
    }
    let named =
        qd.ident.is_some() || matches!(current_of::cursor(pstmt), current_of::Cursor::Identity);
    (qd.ident, qd.ident_held, qd.pinned, qd.shelf_ok) = (None, None, None, false);
    let mut copy = None;
    if named && pstmt.asWritten.scan != 0 && qd.instrument_options == 0 {
        let ctx = Rc::new(gravity_driver::mem::root::Root::new("GravityEntryIdentity"));
        copy = current_of::written::junk_plan(raw::identity_mcx(&ctx), pstmt)?;
        qd.ident = copy.is_some().then_some(ctx);
    }
    let request = rowexec::Request {
        pstmt: copy.unwrap_or(pstmt),
        identity: copy.is_some(),
        source: qd.source_text(),
        snapshot: qd.snapshot.clone(),
        crosscheck: qd.crosscheck.clone(),
        params: qd.params,
        query_env: qd.query_env,
        instrument: qd.instrument_options,
    };
    let mut rows = rowexec::start(request, eflags)?;
    if qd.instrument_options != 0 && eflags & EXEC_FLAG_SKIP_TRIGGERS == 0 {
        let opened = rows.opened();
        qd.trig_level = after_query::level_of(pstmt, &opened, qd.instrument_options)?;
    }
    qd.rows = Some(Box::new(rows)); // alloc: Cold
    qd.state = State::Rows;
    Ok(())
}

pub(super) fn finish(qd: &mut QueryDesc) -> PgResult<()> {
    let r = qd.rows.as_mut().map_or(Ok(()), |r| r.finish());
    if let Some(t) = qd.trig_level.take() {
        qd.triggers = trigger::instr::take(t);
    }
    r
}

pub(super) fn run(
    qd: &mut QueryDesc,
    direction: ScanDirection,
    count: u64,
    dest: &mut DestReceiver<'_>,
) -> PgResult<()> {
    let started = core::mem::take(&mut qd.started);
    match qd.rows.as_mut() {
        Some(rows) => rows.run(direction, count, dest, started),
        None => Err(crate::glue::internal(
            "gravity_entry: ExecutorRun after ExecutorEnd",
        )),
    }
}

/// The desc run by rows in place of the refusal `e`, where it may.
pub(super) fn instead(
    qd: &mut QueryDesc,
    e: Box<types_error::PgError>,
    direction: ScanDirection,
    count: u64,
    dest: &mut DestReceiver<'_>,
) -> PgResult<()> {
    let eflags = qd.eflags;
    if !falls(qd, eflags, &e) {
        return Err(e);
    }
    start(qd, eflags)?;
    run(qd, direction, count, dest)
}

/// An admission's answer, a wall read as none where `rows`.
pub fn admitted<T>(rows: bool, r: PgResult<Option<T>>) -> PgResult<Option<T>> {
    match r {
        Err(e) if rows && crate::runner::walled(&e) => Ok(None),
        r => r,
    }
}

/// The served run's error `e`: a wall (`runner::walled`) met before a row went out runs the statement by rows, from its
/// start, if nothing of it shows (`Mark::clean`).
#[inline(never)]
pub(super) fn again(
    qd: &mut QueryDesc,
    e: Box<types_error::PgError>,
    mark: crate::runner::Mark,
    direction: ScanDirection,
    count: u64,
    dest: &mut DestReceiver<'_>,
) -> PgResult<()> {
    let (eflags, pstmt) = (qd.eflags, qd.plannedstmt());
    let Some(s) = qd.serve.as_ref().filter(|s| s.sent == 0 && !s.fill_rows) else {
        return Err(e);
    };
    if !falls(qd, eflags, &e) {
        return Err(e);
    }
    let untouched = !s.run.is_open() && !s.keys_done && !s.started;
    let unsent = !s.completion || matches!(dest, DestReceiver::CopyOut(st) if st.processed == 0);
    // under an enclosing query's bracket (an RI action's) what the run filed is not told from that query's
    let own = s.cmd == gravity_program::Cmd::Select || eflags & EXEC_FLAG_SKIP_TRIGGERS == 0;
    let repeatable = || own && unsent && mark.clean(pstmt);
    if !untouched && !repeatable() {
        return Err(e);
    }
    let started = s.started;
    start(qd, eflags)?;
    qd.started = started;
    run(qd, direction, count, dest)
}

/// WHERE CURRENT OF a cursor run by rows, else `None`.
pub(super) fn current(
    portal: &types_portal::Portal<'static>,
    qd: &mut QueryDesc,
    name: &str,
    table: types_core::Oid,
    table_name: &str,
) -> Option<PgResult<Option<types_tuple::ItemPointerData>>> {
    let pstmt = qd.plannedstmt();
    let rows = qd.rows.as_mut()?;
    Some(if !pstmt.rowMarks.is_nil() {
        let locked = rows.locked(table).filter(|t| t.ip_posid != 0);
        let locked = locked.map_or(gravity_abi::ScanPos::default(), |t| {
            gravity_abi::ScanPos::row(
                table,
                types_tuple::itemptr::ItemPointerGetBlockNumberNoCheck(&t),
                t.ip_posid,
            )
        });
        current_of::current_rowmark(
            portal,
            pstmt,
            qd.unpruned.as_deref(),
            locked,
            name,
            table,
            table_name,
        )
    } else if qd.ident.is_none() && materialized(portal, pstmt) {
        Err(current_of::not_simply_updatable(name, table_name))
    } else {
        current_of::current(portal, pstmt, rows.position(), name, table, table_name)
    })
}
