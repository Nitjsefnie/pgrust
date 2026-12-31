//! execAsync.c, the requestee's side: requests, waits and notices handed to the child node.

use ::executils::{AsyncRequest, AsyncWaitCtx, EStateData};
use ::types_error::PgResult;

use crate::procnode::PlanStateNode;

/// `ExecAsyncRequest`.
pub(crate) fn exec_async_request<'mcx>(
    node: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
    areq: &mut AsyncRequest,
) -> PgResult<()> {
    match node {
        PlanStateNode::ForeignScan(fs) => {
            ::nodeforeignscan::exec_async_foreign_scan_request(&mut fs.state, estate, areq)
        }
        PlanStateNode::Instrumented(w) => {
            let idx = w.instr_idx as usize;
            ::instrument::instr_start_node(&mut estate.es_instrumentation[idx]);
            let r = exec_async_request(&mut w.inner, estate, areq);
            let n = if areq.result.is_some() { 1.0 } else { 0.0 };
            ::instrument::instr_stop_node(&mut estate.es_instrumentation[idx], n);
            r
        }
        other => Err(crate::execami::unrecognized_node_type(other)),
    }
}

/// `ExecAsyncConfigureWait`: at most one event, its user_data the request_index.
pub(crate) fn exec_async_configure_wait<'mcx>(
    node: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
    areq: &mut AsyncRequest,
    wait: &AsyncWaitCtx,
) -> PgResult<()> {
    match node {
        PlanStateNode::ForeignScan(fs) => {
            ::nodeforeignscan::exec_async_foreign_scan_configure_wait(
                &mut fs.state,
                estate,
                areq,
                wait,
            )
        }
        PlanStateNode::Instrumented(w) => {
            let idx = w.instr_idx as usize;
            ::instrument::instr_start_node(&mut estate.es_instrumentation[idx]);
            let r = exec_async_configure_wait(&mut w.inner, estate, areq, wait);
            ::instrument::instr_stop_node(&mut estate.es_instrumentation[idx], 0.0);
            r
        }
        other => Err(crate::execami::unrecognized_node_type(other)),
    }
}

/// `ExecAsyncNotify`.
pub(crate) fn exec_async_notify<'mcx>(
    node: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
    areq: &mut AsyncRequest,
) -> PgResult<()> {
    match node {
        PlanStateNode::ForeignScan(fs) => {
            ::nodeforeignscan::exec_async_foreign_scan_notify(&mut fs.state, estate, areq)
        }
        PlanStateNode::Instrumented(w) => {
            let idx = w.instr_idx as usize;
            ::instrument::instr_start_node(&mut estate.es_instrumentation[idx]);
            let r = exec_async_notify(&mut w.inner, estate, areq);
            let n = if areq.result.is_some() { 1.0 } else { 0.0 };
            ::instrument::instr_stop_node(&mut estate.es_instrumentation[idx], n);
            r
        }
        other => Err(crate::execami::unrecognized_node_type(other)),
    }
}
