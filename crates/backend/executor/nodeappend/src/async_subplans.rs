//! Asynchronous subplans of an Append (nodeAppend.c, ExecAppendAsync*).

use super::*;

pub(super) fn exec_append_async_reset<'mcx, D: AppendAsyncDriver<'mcx>>(
    node: &mut AppendState<'mcx>,
    estate: &mut EStateData<'mcx>,
    driver: &mut D,
) -> PgResult<()> {
    // We should never be called when there are no async subplans.
    debug_assert!(node.as_nasyncplans > 0);
    // Drain pending async requests if any.
    node.as_syncdone = true;
    loop {
        node.as_asyncresults.clear();
        node.as_needrequest = Bitmapset::empty();
        let mut found = false;
        let mut i = node.as_asyncplans.next_member(-1);
        while i >= 0 {
            let areq = node.as_asyncrequests[i as usize].expect("async subplan has a request");
            if areq.callback_pending {
                found = true;
                break;
            }
            i = node.as_asyncplans.next_member(i);
        }
        if !found {
            break;
        }
        postgres_seams::check_for_interrupts::call()?;
        // Wait or poll for async events.
        exec_append_async_event_wait(node, estate, driver)?;
    }
    // Reset async requests.
    let mut i = node.as_asyncplans.next_member(-1);
    while i >= 0 {
        let areq = node.as_asyncrequests[i as usize]
            .as_mut()
            .expect("async subplan has a request");
        debug_assert!(!areq.callback_pending);
        areq.request_complete = false;
        areq.result = None;
        i = node.as_asyncplans.next_member(i);
    }
    // Reset state variables.
    debug_assert!(node.as_asyncresults.is_empty());
    debug_assert!(node.as_needrequest.is_empty());
    node.as_nasyncremain = 0;
    Ok(())
}

pub(super) enum AsyncNext {
    Tuple(ExecSlotId),
    /// All sync + async subplans exhausted (C's cleared result slot).
    Done,
    /// Async work drained; continue with the current sync subplan.
    SyncContinue,
}

// ExecAsyncRequest (execAsync.c) + the ExecAsyncResponse that follows it.
pub(super) fn async_dispatch_request<'mcx, D: AppendAsyncDriver<'mcx>>(
    node: &mut AppendState<'mcx>,
    estate: &mut EStateData<'mcx>,
    driver: &mut D,
    i: usize,
) -> PgResult<()> {
    let mut areq = node.as_asyncrequests[i].expect("async subplan has a request");
    debug_assert!(areq.request_index == i as i32);
    driver.async_request(estate, &mut areq)?;
    node.as_asyncrequests[i] = Some(areq);
    exec_async_append_response(node, estate.es_query_cxt, i)
}

pub(super) fn exec_async_append_response<'mcx>(
    node: &mut AppendState<'mcx>,
    mcx: ::mcx::Mcx<'mcx>,
    i: usize,
) -> PgResult<()> {
    let areq = node.as_asyncrequests[i].expect("async subplan has a request");
    if !areq.request_complete {
        debug_assert!(areq.callback_pending);
        return Ok(());
    }
    match areq.result {
        None => {
            debug_assert!(!areq.callback_pending);
            node.as_nasyncremain -= 1;
        }
        Some(slot) => {
            debug_assert!((node.as_asyncresults.len() as i32) < node.as_nasyncplans);
            node.as_asyncresults.push(slot);
            // Ready for a new request, but don't launch it here (C's note).
            node.as_needrequest.add_member(mcx, areq.request_index)?;
        }
    }
    Ok(())
}

pub(super) fn exec_append_async_begin<'mcx, D: AppendAsyncDriver<'mcx>>(
    node: &mut AppendState<'mcx>,
    estate: &mut EStateData<'mcx>,
    driver: &mut D,
) -> PgResult<()> {
    // Backward scan is not supported by async-aware Appends.
    debug_assert!(estate.es_direction == ScanDirection::ForwardScanDirection);
    debug_assert!(node.as_nplans > 0);
    debug_assert!(node.as_nasyncplans > 0);
    if !node.as_valid_subplans_identified {
        identify_valid_subplans(node, estate)?;
        classify_matching_subplans(node, estate.es_query_cxt)?;
    }
    node.as_syncdone = node.as_valid_subplans.is_empty();
    node.as_nasyncremain = node.as_valid_asyncplans.num_members();
    if node.as_nasyncremain == 0 {
        return Ok(());
    }
    let mut i = node.as_valid_asyncplans.next_member(-1);
    while i >= 0 {
        debug_assert!(
            !node.as_asyncrequests[i as usize]
                .expect("async subplan has a request")
                .callback_pending
        );
        async_dispatch_request(node, estate, driver, i as usize)?;
        i = node.as_valid_asyncplans.next_member(i);
    }
    Ok(())
}

pub(super) fn exec_append_async_get_next<'mcx, D: AppendAsyncDriver<'mcx>>(
    node: &mut AppendState<'mcx>,
    estate: &mut EStateData<'mcx>,
    driver: &mut D,
) -> PgResult<AsyncNext> {
    debug_assert!(node.as_nasyncremain > 0);
    if let Some(slot) = exec_append_async_request(node, estate, driver)? {
        return Ok(AsyncNext::Tuple(slot));
    }
    while node.as_nasyncremain > 0 {
        if init_small::globals::InterruptPending() {
            postgres_seams::check_for_interrupts::call()?;
        }
        exec_append_async_event_wait(node, estate, driver)?;
        if let Some(slot) = exec_append_async_request(node, estate, driver)? {
            return Ok(AsyncNext::Tuple(slot));
        }
        // Break from loop if there's any sync subplan that isn't complete.
        if !node.as_syncdone {
            break;
        }
    }
    if node.as_syncdone {
        debug_assert!(node.as_nasyncremain == 0);
        return Ok(AsyncNext::Done);
    }
    Ok(AsyncNext::SyncContinue)
}

pub(super) fn exec_append_async_request<'mcx, D: AppendAsyncDriver<'mcx>>(
    node: &mut AppendState<'mcx>,
    estate: &mut EStateData<'mcx>,
    driver: &mut D,
) -> PgResult<Option<ExecSlotId>> {
    if node.as_needrequest.is_empty() {
        debug_assert!(node.as_asyncresults.is_empty());
        return Ok(None);
    }
    if let Some(slot) = node.as_asyncresults.pop() {
        return Ok(Some(slot));
    }
    // Take the set out first: responses re-add ready subplans to a fresh one.
    let needrequest = std::mem::replace(&mut node.as_needrequest, Bitmapset::empty());
    let mut i = needrequest.next_member(-1);
    while i >= 0 {
        async_dispatch_request(node, estate, driver, i as usize)?;
        i = needrequest.next_member(i);
    }
    Ok(node.as_asyncresults.pop())
}

pub(super) fn exec_append_async_event_wait<'mcx, D: AppendAsyncDriver<'mcx>>(
    node: &mut AppendState<'mcx>,
    estate: &mut EStateData<'mcx>,
    driver: &mut D,
) -> PgResult<()> {
    debug_assert!(node.as_nasyncremain > 0);
    let nevents = node.as_nasyncplans + 2;
    // -1: wait until at least one event; 0: poll without waiting.
    let timeout: i64 = if node.as_syncdone { -1 } else { 0 };
    let set = waiteventset::CreateWaitEventSet(nevents)?;
    // The set is an owner resource with no Drop: free on every path.
    let r = event_wait_body(node, estate, driver, set, nevents, timeout);
    waiteventset::FreeWaitEventSet(set);
    r
}

pub(super) fn event_wait_body<'mcx, D: AppendAsyncDriver<'mcx>>(
    node: &mut AppendState<'mcx>,
    estate: &mut EStateData<'mcx>,
    driver: &mut D,
    set: ::types_storage::waiteventset::WaitEventSetHandle,
    nevents: i32,
    timeout: i64,
) -> PgResult<()> {
    waiteventset::AddWaitEventToSet(set, WL_EXIT_ON_PM_DEATH, PGINVALID_SOCKET, None, None)?;
    // Give each waiting subplan a chance to add an event.
    let mut i = node.as_asyncplans.next_member(-1);
    while i >= 0 {
        let mut areq = node.as_asyncrequests[i as usize].expect("async subplan has a request");
        if areq.callback_pending {
            let ctx = AsyncWaitCtx {
                set,
                needrequest_empty: node.as_needrequest.is_empty(),
            };
            driver.async_configure_wait(estate, &mut areq, &ctx)?;
            node.as_asyncrequests[i as usize] = Some(areq);
            exec_async_append_response(node, estate.es_query_cxt, i as usize)?;
        }
        i = node.as_asyncplans.next_member(i);
    }
    if waiteventset::GetNumRegisteredWaitEvents(set) == 1 {
        return Ok(());
    }
    waiteventset::AddWaitEventToSet(
        set,
        WL_LATCH_SET,
        PGINVALID_SOCKET,
        init_small::globals::MyLatch(),
        None,
    )?;
    let nevents = (nevents as usize).min(EVENT_BUFFER_SIZE);
    let mut occurred = [WaitEvent::default(); EVENT_BUFFER_SIZE];
    let n = waiteventset::WaitEventSetWait(
        set,
        timeout,
        &mut occurred[..nevents],
        WAIT_EVENT_APPEND_READY,
    )?;
    for w in &occurred[..n.max(0) as usize] {
        if w.events & WL_SOCKET_READABLE != 0 {
            let i = w
                .user_data
                .expect("async subplan registered its request index") as usize;
            let mut areq = node.as_asyncrequests[i].expect("async subplan has a request");
            if areq.callback_pending {
                // Unset before dispatching: the callback may re-arm it.
                areq.callback_pending = false;
                driver.async_notify(estate, &mut areq)?;
                node.as_asyncrequests[i] = Some(areq);
                exec_async_append_response(node, estate.es_query_cxt, i)?;
            }
        }
        if w.events & WL_LATCH_SET != 0 {
            latch::ResetLatch(init_small::globals::MyLatch().expect("backend latch"));
            postgres_seams::check_for_interrupts::call()?;
        }
    }
    Ok(())
}

// classify_matching_subplans (nodeAppend.c): split as_valid_subplans into
// sync (kept there) and async (as_valid_asyncplans).
pub(super) fn classify_matching_subplans<'mcx>(
    node: &mut AppendState<'mcx>,
    mcx: ::mcx::Mcx<'mcx>,
) -> PgResult<()> {
    debug_assert!(node.as_valid_subplans_identified);
    debug_assert!(node.as_valid_asyncplans.is_empty());
    if node.as_valid_subplans.is_empty() {
        node.as_syncdone = true;
        node.as_nasyncremain = 0;
        return Ok(());
    }
    if !node.as_valid_subplans.overlap(&node.as_asyncplans) {
        node.as_nasyncremain = 0;
        return Ok(());
    }
    let valid_asyncplans = node.as_asyncplans.intersect(&node.as_valid_subplans, mcx)?;
    // Adjust the valid subplans to contain sync subplans only.
    node.as_valid_subplans.del_members(&valid_asyncplans);
    node.as_valid_asyncplans = valid_asyncplans;
    Ok(())
}
