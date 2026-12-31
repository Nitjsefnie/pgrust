// nodeAppend.c: subplans one after another or asynchronous, with partitions pruned at run time.
#![allow(non_snake_case)]

use ::execpartition::pruning::PartitionPruneState;
use ::executils::{AsyncRequest, AsyncWaitCtx, EStateData, ExecSlotId};
use ::types_core::PGINVALID_SOCKET;
use ::types_error::PgResult;
use ::types_nodes::bitmapset::Bitmapset;
use ::types_nodes::plannodes::Append;
use ::types_scan::ScanDirection;
use ::types_slot::EXEC_FLAG_MARK;
use ::types_storage::waiteventset::{
    WaitEvent, WL_EXIT_ON_PM_DEATH, WL_LATCH_SET, WL_SOCKET_READABLE,
};

pub fn init_seams() {}

mod async_subplans;
use async_subplans::*;
#[cfg(test)]
mod tests;

const INVALID_SUBPLAN_INDEX: i32 = -1;
const EVENT_BUFFER_SIZE: usize = 16;
// wait_event.h PG_WAIT_IPC; AppendReady is IPC row 0 (wait_event_names.txt).
const WAIT_EVENT_APPEND_READY: u32 = 0x0800_0000;

/// execAsync.c's requestee-side surface plus the sync child pull, provided by
/// the host executor (it alone names the child PlanState types); the
/// requestor half (ExecAsyncAppendResponse) runs here after each call.
pub trait AppendAsyncDriver<'mcx> {
    fn fetch_subplan(
        &mut self,
        estate: &mut EStateData<'mcx>,
        i: usize,
    ) -> PgResult<Option<ExecSlotId>>;
    fn async_request(
        &mut self,
        estate: &mut EStateData<'mcx>,
        areq: &mut AsyncRequest,
    ) -> PgResult<()>;
    fn async_configure_wait(
        &mut self,
        estate: &mut EStateData<'mcx>,
        areq: &mut AsyncRequest,
        wait: &AsyncWaitCtx,
    ) -> PgResult<()>;
    fn async_notify(
        &mut self,
        estate: &mut EStateData<'mcx>,
        areq: &mut AsyncRequest,
    ) -> PgResult<()>;
}

pub struct AppendState<'mcx> {
    pub plan: &'mcx Append<'mcx>,
    as_whichplan: i32,
    as_begun: bool,
    as_nplans: usize,
    as_prune_state: Option<Box<PartitionPruneState<'mcx>>>,
    as_valid_subplans_identified: bool,
    as_valid_subplans: Bitmapset<'mcx>,
    as_syncdone: bool,
    as_nasyncplans: i32,
    as_asyncplans: Bitmapset<'mcx>,
    // Indexed by compacted subplan index; None on sync slots.
    as_asyncrequests: ::mcx::PgVec<'mcx, Option<AsyncRequest>>,
    // LIFO of not-yet-returned async results (C as_asyncresults+count).
    as_asyncresults: ::mcx::PgVec<'mcx, ExecSlotId>,
    as_needrequest: Bitmapset<'mcx>,
    as_valid_asyncplans: Bitmapset<'mcx>,
    as_nasyncremain: i32,
}

pub fn exec_init_append<'mcx>(
    node: &'mcx Append<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
    nplans: usize,
    prune_state: Option<Box<PartitionPruneState<'mcx>>>,
    asyncplans: Bitmapset<'mcx>,
    nasyncplans: i32,
) -> PgResult<AppendState<'mcx>> {
    debug_assert!(eflags & EXEC_FLAG_MARK == 0);
    debug_assert!(nasyncplans == asyncplans.num_members());
    let mcx = estate.es_query_cxt;
    let mut st = AppendState {
        plan: node,
        as_whichplan: INVALID_SUBPLAN_INDEX,
        as_begun: false,
        as_nplans: nplans,
        as_prune_state: prune_state,
        as_valid_subplans_identified: false,
        as_valid_subplans: Bitmapset::empty(),
        as_syncdone: false,
        as_nasyncplans: nasyncplans,
        as_asyncplans: asyncplans,
        as_asyncrequests: ::mcx::PgVec::new_in(mcx),
        as_asyncresults: ::mcx::PgVec::new_in(mcx),
        as_needrequest: Bitmapset::empty(),
        as_valid_asyncplans: Bitmapset::empty(),
        as_nasyncremain: 0,
    };
    let do_exec_prune = st.as_prune_state.as_ref().is_some_and(|p| p.do_exec_prune);
    if !do_exec_prune && nplans > 0 {
        ::partprune::bms_add_range(mcx, &mut st.as_valid_subplans, 0, nplans as i32 - 1)?;
        st.as_valid_subplans_identified = true;
    }
    if nasyncplans > 0 {
        st.as_asyncrequests
            .try_reserve_exact(nplans)
            .map_err(|_| mcx.oom(nplans))?;
        let requestor_id = ::executils::next_async_requestor_id();
        for i in 0..nplans {
            st.as_asyncrequests
                .push(if st.as_asyncplans.is_member(i as i32) {
                    Some(AsyncRequest {
                        requestor_id,
                        request_index: i as i32,
                        callback_pending: false,
                        request_complete: false,
                        result: None,
                    })
                } else {
                    None
                });
        }
        st.as_asyncresults
            .try_reserve_exact(nasyncplans as usize)
            .map_err(|_| mcx.oom(nasyncplans as usize))?;
        if st.as_valid_subplans_identified {
            classify_matching_subplans(&mut st, mcx)?;
        }
    }
    Ok(st)
}

fn identify_valid_subplans<'mcx>(
    node: &mut AppendState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    if !node.as_valid_subplans_identified {
        let ps = node
            .as_prune_state
            .as_mut()
            .expect("unidentified valid set implies an exec prune state");
        node.as_valid_subplans =
            ::execpartition::pruning::exec_find_matching_subplans(ps, estate, false, None)?;
        node.as_valid_subplans_identified = true;
    }
    Ok(())
}

// choose_next_subplan_locally (nodeAppend.c).
fn choose_next_subplan_locally<'mcx>(
    node: &mut AppendState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<bool> {
    debug_assert!(node.as_nplans > 0);
    if node.as_syncdone {
        return Ok(false);
    }
    let mut whichplan = node.as_whichplan;
    if whichplan == INVALID_SUBPLAN_INDEX {
        if node.as_nasyncplans > 0 {
            // ExecAppendAsyncBegin already filled as_valid_subplans.
            debug_assert!(node.as_valid_subplans_identified);
        } else {
            identify_valid_subplans(node, estate)?;
        }
        whichplan = -1;
    }
    debug_assert!(whichplan >= -1 && whichplan <= node.as_nplans as i32);
    let nextplan = if estate.es_direction == ScanDirection::ForwardScanDirection {
        node.as_valid_subplans.next_member(whichplan)
    } else {
        node.as_valid_subplans.prev_member(whichplan)
    };
    if nextplan < 0 {
        if node.as_nasyncplans > 0 {
            node.as_syncdone = true;
        }
        return Ok(false);
    }
    node.as_whichplan = nextplan;
    Ok(true)
}

/// `ExecAppend`.
pub fn exec_append<'mcx, D: AppendAsyncDriver<'mcx>>(
    node: &mut AppendState<'mcx>,
    estate: &mut EStateData<'mcx>,
    driver: &mut D,
) -> PgResult<Option<ExecSlotId>> {
    if !node.as_begun {
        debug_assert!(node.as_whichplan == INVALID_SUBPLAN_INDEX);
        debug_assert!(!node.as_syncdone);
        if node.as_nplans == 0 {
            return Ok(None);
        }
        if node.as_nasyncplans > 0 {
            exec_append_async_begin(node, estate, driver)?;
        }
        if !choose_next_subplan_locally(node, estate)? && node.as_nasyncremain == 0 {
            return Ok(None);
        }
        debug_assert!(
            node.as_syncdone
                || (node.as_whichplan >= 0 && (node.as_whichplan as usize) < node.as_nplans)
        );
        node.as_begun = true;
    }
    loop {
        if init_small::globals::InterruptPending() {
            postgres_seams::check_for_interrupts::call()?;
        }
        if node.as_syncdone || !node.as_needrequest.is_empty() {
            match exec_append_async_get_next(node, estate, driver)? {
                AsyncNext::Tuple(slot) => return Ok(Some(slot)),
                AsyncNext::Done => return Ok(None),
                AsyncNext::SyncContinue => {
                    debug_assert!(!node.as_syncdone);
                    debug_assert!(node.as_needrequest.is_empty());
                }
            }
        }
        let whichplan = node.as_whichplan;
        debug_assert!(whichplan >= 0 && (whichplan as usize) < node.as_nplans);
        if let Some(slot) = driver.fetch_subplan(estate, whichplan as usize)? {
            return Ok(Some(slot));
        }
        // Wait or poll for async events before the end-of-iteration check:
        // it might drain the remaining async subplans.
        if node.as_nasyncremain > 0 {
            exec_append_async_event_wait(node, estate, driver)?;
        }
        if !choose_next_subplan_locally(node, estate)? && node.as_nasyncremain == 0 {
            return Ok(None);
        }
    }
}

pub fn exec_end_append(node: &mut AppendState<'_>) {
    node.as_prune_state = None;
}

// ExecReScanAppend (nodeAppend.c), node-local half: the host rescans the
// subplans after this returns (C rescans them after the async reset too).
pub fn exec_rescan_append<'mcx, D: AppendAsyncDriver<'mcx>>(
    node: &mut AppendState<'mcx>,
    estate: &mut EStateData<'mcx>,
    driver: &mut D,
) -> PgResult<()> {
    // If there are any async subplans, reset async requests made for them.
    if node.as_nasyncplans > 0 {
        exec_append_async_reset(node, estate, driver)?;
    }
    node.as_whichplan = INVALID_SUBPLAN_INDEX;
    node.as_syncdone = false;
    node.as_begun = false;
    Ok(())
}

pub fn exec_rescan_append_chg<'mcx, D: AppendAsyncDriver<'mcx>>(
    node: &mut AppendState<'mcx>,
    estate: &mut EStateData<'mcx>,
    driver: &mut D,
    chg: &Bitmapset<'mcx>,
) -> PgResult<()> {
    if node.as_nasyncplans > 0 {
        exec_append_async_reset(node, estate, driver)?;
    }
    if let Some(ps) = node.as_prune_state.as_ref() {
        if chg.overlap(&ps.execparamids) {
            node.as_valid_subplans_identified = false;
            node.as_valid_subplans = Bitmapset::empty();
            node.as_valid_asyncplans = Bitmapset::empty();
        }
    }
    node.as_whichplan = INVALID_SUBPLAN_INDEX;
    node.as_syncdone = false;
    node.as_begun = false;
    Ok(())
}

// Exempt: as_prune_state is a droppy owner, released by exec_end_append.
mcx::forget_safe_struct!(
    AppendState<'_> { plan, as_whichplan, as_begun, as_nplans, as_valid_subplans_identified, as_valid_subplans, as_syncdone, as_nasyncplans,
        as_asyncplans, as_asyncrequests, as_asyncresults, as_needrequest,
        as_valid_asyncplans, as_nasyncremain; as_prune_state },
);
