use super::*;

pub(super) fn start_ours(h: QueryDescHandle, eflags: i32) -> PgResult<()> {
    let r = start_once(h, eflags);
    if r.is_err() || !with_desc(h, |qd| qd.scales == Scales::Leave) {
        return r;
    }
    let r = gravity_decompose::effects::unscaled(|| start_once(h, eflags));
    // refused without: only a value of another scale ends it
    let kept = r
        .as_ref()
        .is_err_and(|e| crate::runner::refusal_of(e).is_some());
    with_desc(h, |qd| {
        qd.scales = if kept { Scales::Keep } else { Scales::Ask }
    });
    if kept {
        start_once(h, eflags)
    } else {
        r
    }
}

/// The columns' scales (`runner::off_scales`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scales {
    Ask,
    /// Nothing started: `start_ours` starts without.
    Leave,
    Keep,
}

pub(super) fn leaves_scales(qd: &mut QueryDesc, a: &crate::Admitted) -> PgResult<bool> {
    let off = qd.scales == Scales::Ask && crate::runner::off_scales(a)?;
    if off {
        qd.scales = Scales::Leave;
    }
    Ok(off)
}

pub(super) fn restartable(dest: CommandDest) -> bool {
    matches!(
        dest,
        CommandDest::Remote
            | CommandDest::RemoteExecute
            | CommandDest::RemoteSimple
            | CommandDest::Spi
            | CommandDest::Tuplestore
            | CommandDest::None
            | CommandDest::SqlFunction
            | CommandDest::CopyOut
    )
}

/// v5 errorhold: a licensed serve no plan-order run could follow is released, for a start in plan order.
pub(super) fn unserve_unrestartable(qd: &mut QueryDesc) -> bool {
    if crate::runner::in_plan_order() || qd.state != State::Serving || restartable(qd.dest) {
        return false;
    }
    if !qd
        .serve
        .as_ref()
        .is_some_and(|s| crate::runner::rechecks(&s.a, qd.plannedstmt()))
    {
        return false;
    }
    if run::close(qd, false).is_err() {
        return false;
    }
    if let Some(serve) = qd.serve.take() {
        let (home, key) = (serve.home, serve.key);
        keyed::release(home, key, qd.cplan, qd.plannedstmt(), serve.a);
    }
    qd.state = State::Created;
    true
}

pub(super) fn start_unlicensed(h: QueryDescHandle, eflags: i32) -> PgResult<()> {
    let start = || gravity_decompose::effects::unscaled(|| start_ours(h, eflags));
    let refused = |r: &PgResult<()>| {
        r.as_ref()
            .is_err_and(|e| crate::runner::refusal_of(e).is_some())
    };
    let r = start(); // ends a licence for statistics
    let licensed = r.is_ok() && with_desc(h, unserve_unrestartable);
    if !licensed && !refused(&r) {
        return r;
    }
    let r = crate::runner::plan_order(|| start_ours(h, eflags));
    // its departure's error is a refusal then (`unrechecked`)
    if refused(&r) {
        start()
    } else {
        r
    }
}

/// v5 errorhold: a licensed program's error before any row that `recheck` could not re-run in plan order is a refusal
/// (`RECHECK`), never an error PostgreSQL's order may not raise; a resource error is the statement's
/// (`runner::surfaces_over_refusal`). Any other error is the statement's as it is.
/// D3620: out of line, so `run_entry`'s frame (on every nested statement's stack path) does not hold its locals.
#[inline(never)]
pub(super) fn unrechecked(
    qd: &QueryDesc,
    e: Box<types_error::PgError>,
) -> Box<types_error::PgError> {
    if crate::runner::off_scale(&e) {
        crate::runner::off_scale_met();
    }
    const RECHECK: &str = "recheck: a licensed departure raised before any row and its plan-order run cannot start here";
    let licensed = crate::runner::reruns(&e)
        && qd
            .serve
            .as_ref()
            .is_some_and(|s| s.sent == 0 && crate::runner::rechecks(&s.a, qd.plannedstmt()));
    if licensed && !crate::runner::surfaces_over_refusal(&e) {
        return crate::runner::refused(RECHECK);
    }
    e
}
