//! The rows a scrollable cursor keeps: filled as far as it was read, or at the first backward fetch (`settle_cursor`).

use super::*;

pub(crate) fn rewind_replays(portal: &Portal<'static>) -> bool {
    let p = portal.borrow();
    if (p.cursorOptions & CURSOR_OPT_SCROLL) == 0
        || p.stmts.is_null()
        || !execmain_seams::cursor_plan_rewind_replays::is_installed()
    {
        return false;
    }
    let stmts: &[PlannedStmt<'static>] = stmt_list::resolve(p.stmts);
    stmts
        .first()
        .is_some_and(execmain_seams::cursor_plan_rewind_replays::call)
}

pub(crate) fn cursor_read_store(portal: &Portal<'static>) -> TuplestoreHandle {
    let p = portal.borrow();
    if !p.cursorStore.is_null() {
        p.cursorStore
    } else {
        p.holdStore
    }
}

/// Ends a lazy cursor's reading without a store: the plan runs again to the row the portal stands on, into the store,
/// whose reader is left there. PostgreSQL walks the scan back instead; the rows are the same (`cursor_plan_rereads`).
pub fn settle_cursor(portal: &Portal<'static>) -> PgResult<()> {
    let (query_desc, pos, at_start, at_end) = {
        let mut p = portal.borrow_mut();
        if !core::mem::take(&mut p.cursorLazy) || p.queryDesc.is_null() {
            return Ok(());
        }
        (p.queryDesc, p.portalPos, p.atStart, p.atEnd)
    };
    if at_start && !at_end {
        return Ok(());
    }
    let snap = execmain_seams::query_desc_snapshot::call(query_desc)
        .expect("queryDesc->snapshot set while executor is active");
    snapmgr::PushActiveSnapshot(&snap)?;
    execmain_seams::executor_rewind::call(query_desc)?;
    snapmgr::PopActiveSnapshot()?;
    fill_portal_store_to(portal, if at_end { 0 } else { pos })?;
    let store = cursor_read_store(portal);
    let have = tuplestore_hold_seams::tuplestore_tuple_count::call(store) as u64;
    // Past the last row the reader stands at the end, as after a forward fetch that ran short.
    let skip = pos.saturating_add(u64::from(at_end)).min(i64::MAX as u64) as i64;
    if have != pos
        || tuplestore_hold_seams::tuplestore_skiptuples::call(store, skip, true)? == at_end
    {
        return Err(ereport(ERROR)
            .errmsg_internal("unexpected end of tuple stream")
            .into_error()
            .into());
    }
    Ok(())
}

fn ensure_cursor_store(portal: &Portal<'static>) -> PgResult<()> {
    debug_assert!(portal.borrow().cursorStoreArmed);
    let hold = (portal.borrow().cursorOptions & CURSOR_OPT_HOLD) != 0;
    let store_missing = {
        let p = portal.borrow();
        p.cursorStore.is_null() && p.holdStore.is_null()
    };
    if store_missing {
        if hold {
            portalmem::PortalCreateHoldStore(portal)?;
        } else {
            let store = tuplestore_hold_seams::tuplestore_begin_heap_cursor::call(true, false)?;
            portal.borrow_mut().cursorStore = store;
        }
    }
    // A never-run WITH HOLD cursor reaches its first fill at COMMIT with the
    // holdStore already minted by HoldPortal — the sidecar must still ride along.
    if portal.borrow().currentOfEligible == Some(true) && portal.borrow().cursorTidStore.is_null() {
        let sidecar = tuplestore_hold_seams::tuplestore_begin_heap_cursor::call(true, hold)?;
        portal.borrow_mut().cursorTidStore = sidecar;
    }
    Ok(())
}

/// The tuplestore keeps the ACTIVE eof reader at EOF across appends. RunFromStore
/// can overshoot only when the store is short of the fetch — which fill_to only
/// permits at fill exhaustion, after which no append ever happens.
pub fn fill_portal_store_to(portal: &Portal<'static>, target_rows: u64) -> PgResult<()> {
    ensure_cursor_store(portal)?;
    if portal.borrow().cursorFillExhausted {
        return Ok(());
    }
    let store = cursor_read_store(portal);
    let have = tuplestore_hold_seams::tuplestore_tuple_count::call(store) as u64;
    if target_rows != 0 && have >= target_rows {
        return Ok(());
    }
    let query_desc = portal.borrow().queryDesc;
    debug_assert!(
        !query_desc.is_null(),
        "fill_to on a portal without an executor"
    );
    let deficit = if target_rows == 0 {
        0
    } else {
        target_rows - have
    };
    let hold = (portal.borrow().cursorOptions & CURSOR_OPT_HOLD) != 0;
    let eligible = portal.borrow().currentOfEligible == Some(true);
    let tid_store = portal.borrow().cursorTidStore;

    let mut treceiver = tcop_dest::CreateDestReceiver(CommandDest::Tuplestore);
    tcop_dest::SetTuplestoreDestReceiverParams(&mut treceiver, store, hold, None, None);

    let snap = execmain_seams::query_desc_snapshot::call(query_desc)
        .expect("queryDesc->snapshot set while executor is active");
    snapmgr::PushActiveSnapshot(&snap)?;
    if eligible {
        // Deficit 0 (FETCH ALL) is a u64::MAX-count run: a fill-to-EOF must still
        // capture because MOVE BACKWARD after FETCH ALL resolves CURRENT OF from the sidecar.
        debug_assert!(!tid_store.is_null());
        tcop_dest::SetTuplestoreCaptureSidecar(&mut treceiver, tid_store);
        let effective = if deficit == 0 { u64::MAX } else { deficit };
        execmain_seams::executor_run::call(
            query_desc,
            ForwardScanDirection,
            effective,
            &mut treceiver,
        )?;
        let nprocessed = execmain_seams::query_desc_es_processed::call(query_desc);
        if deficit == 0 || nprocessed < deficit {
            portal.borrow_mut().cursorFillExhausted = true;
        }
    } else {
        execmain_seams::executor_run::call(
            query_desc,
            ForwardScanDirection,
            deficit,
            &mut treceiver,
        )?;
        let nprocessed = execmain_seams::query_desc_es_processed::call(query_desc);
        if deficit == 0 || nprocessed < deficit {
            portal.borrow_mut().cursorFillExhausted = true;
        }
    }
    treceiver.destroy();
    snapmgr::PopActiveSnapshot()?;
    Ok(())
}

/// A pinned plpgsql cursor auto-held at intra-procedure COMMIT was armed WITHOUT
/// CURSOR_OPT_HOLD, so its store is the transaction-scoped `cursorStore`. Persist
/// copies the filled store into the fresh holdStore through the detoasting receiver
/// (source rows are read pre-COMMIT while toast data is alive), then drops the
/// transaction-scoped store and sidecar.
pub fn cursor_store_persist_into_hold(portal: &Portal<'static>) -> PgResult<()> {
    let src = portal.borrow().cursorStore;
    if src.is_null() {
        return Ok(());
    }
    let dst = portal.borrow().holdStore;
    debug_assert!(
        !dst.is_null(),
        "HoldPortal creates the holdStore before persist"
    );
    let tup_desc = portal
        .borrow()
        .tupDesc
        .clone()
        .expect("cursor portal has a tupDesc");
    // SAFETY: portalContext is PgBox'd for address stability and outlives
    // this call (freed only in PortalDrop) — the RunFromStore pattern.
    let ctx: &MemoryContext = unsafe {
        let p = portal.borrow();
        &*(&**p.portalContext.as_ref().expect("portal has portalContext") as *const MemoryContext)
    };
    let mcx = ctx.mcx();
    let mut treceiver = tcop_dest::CreateDestReceiver(CommandDest::Tuplestore);
    tcop_dest::SetTuplestoreDestReceiverParams(&mut treceiver, dst, true, None, None);
    treceiver.startup(CmdType::CMD_SELECT as i32, &tup_desc)?;
    let mut slot =
        exectuples::make_tuple_table_slot(mcx, TupleSlotKind::MinimalTuple, Some(tup_desc));
    tuplestore_hold_seams::tuplestore_rescan::call(src)?;
    while tuplestore_hold_seams::tuplestore_gettupleslot::call(src, true, false, &mut slot)? {
        // C copies through ExecutorRun, whose scan nodes CHECK_FOR_INTERRUPTS
        // per tuple (execScan.h).
        postgres_seams::check_for_interrupts::call()?;
        treceiver.receive_slot(&mut slot)?;
        exectuples::exec_clear_tuple(&mut slot, mcx);
    }
    treceiver.shutdown()?;
    treceiver.destroy();
    drop(slot);
    let (src, sidecar) = {
        let mut p = portal.borrow_mut();
        (
            core::mem::replace(&mut p.cursorStore, TuplestoreHandle::NULL),
            core::mem::replace(&mut p.cursorTidStore, TuplestoreHandle::NULL),
        )
    };
    tuplestore_hold_seams::tuplestore_end::call(src);
    if !sidecar.is_null() {
        tuplestore_hold_seams::tuplestore_end::call(sidecar);
    }
    Ok(())
}
