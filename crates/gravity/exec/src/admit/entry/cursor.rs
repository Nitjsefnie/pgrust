use super::*;

/// `WHERE CURRENT OF`: a portal the entry serves answers here, any other in execCurrentOf.
pub(super) fn exec_current_of(
    cursor_name: Option<&str>,
    cursor_param: i32,
    table_oid: types_core::Oid,
    table_name: &str,
) -> PgResult<Option<types_tuple::ItemPointerData>> {
    let Some(portal) = cursor_name.and_then(|n| portalmem::GetPortalByName(Some(n))) else {
        return (prev().exec_current_of)(cursor_name, cursor_param, table_oid, table_name);
    };
    let h = portal.borrow().queryDesc;
    if h.is_null() {
        // D3580: a portal the runner serves has no desc
        let token = portal.borrow().gravity;
        if token != 0 {
            return crate::runner::portal_current_of(
                &portal,
                token,
                cursor_name.unwrap_or(""),
                table_oid,
                table_name,
            );
        }
        return (prev().exec_current_of)(cursor_name, cursor_param, table_oid, table_name);
    }
    if !is_ours(h) {
        return Err(foreign_error(h));
    }
    // D2798: the cursor's own run evaluates the code that asks
    let name = cursor_name.unwrap_or("");
    let now = running(h, |qd| match (&qd.state, qd.serve.as_ref()) {
        (State::Serving, Some(sv)) if !qd.plannedstmt().rowMarks.is_nil() => {
            current_of::current_rowmark(
                &portal,
                qd.plannedstmt(),
                qd.unpruned.as_deref(),
                sv.run.locked(table_oid),
                name,
                table_oid,
                table_name,
            )
        }
        (_, Some(sv)) if qd.ident.is_some() => current_of::current_running(
            &portal,
            qd.plannedstmt(),
            sv.published(),
            name,
            table_oid,
            table_name,
        ),
        _ if current_of::no_scan_of(qd.plannedstmt(), table_oid)
            || materialized(&portal, qd.plannedstmt()) =>
        {
            Err(current_of::not_simply_updatable(name, table_name))
        }
        _ => Err(current_of::unsupported(name)),
    });
    if let Some(r) = now {
        return r;
    }
    // C5b: es_rowmarks' arm, over the lock host's curCtid
    let marked = with_desc(h, |qd| match (&qd.state, qd.serve.as_ref()) {
        (State::Serving, Some(sv)) if !qd.plannedstmt().rowMarks.is_nil() => {
            Some(current_of::current_rowmark(
                &portal,
                qd.plannedstmt(),
                qd.unpruned.as_deref(),
                sv.run.locked(table_oid),
                cursor_name.unwrap_or(""),
                table_oid,
                table_name,
            ))
        }
        _ => rows::current(&portal, qd, name, table_oid, table_name),
    });
    if let Some(r) = marked {
        return r;
    }
    let ident = with_desc(h, |qd| {
        qd.ident
            .is_some()
            .then(|| (qd.plannedstmt(), qd.serve.as_ref().and_then(|s| s.last_tid)))
    });
    if let Some((pstmt, last)) = ident {
        return current_of::current(
            &portal,
            pstmt,
            last,
            cursor_name.unwrap_or(""),
            table_oid,
            table_name,
        );
    }
    // D3719: nor a scroll cursor's plan PG tops with Material
    if with_desc(h, |qd| {
        current_of::no_scan_of(qd.plannedstmt(), table_oid)
            || materialized(&portal, qd.plannedstmt())
    }) {
        return Err(current_of::not_simply_updatable(
            cursor_name.unwrap_or(""),
            table_name,
        ));
    }
    Err(current_of::unsupported(cursor_name.unwrap_or("")))
}
