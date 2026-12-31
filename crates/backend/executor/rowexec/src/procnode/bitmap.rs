//! BitmapAnd, BitmapOr and their children (execProcnode.c, MultiExecProcNode).

use super::*;

pub(crate) fn init_bitmap_combine<'mcx>(
    bitmapplans: &::types_nodes::list::NodeList<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<BitmapCombineState<'mcx>> {
    let mut substates: ::mcx::PgVec<'mcx, PlanStateNode<'mcx>> =
        ::mcx::PgVec::new_in(estate.es_query_cxt);
    substates
        .try_reserve_exact(bitmapplans.len())
        .map_err(|_| estate.es_query_cxt.oom(bitmapplans.len()))?;
    for subplan in bitmapplans.iter() {
        let state = exec_init_node(Some(subplan), estate, eflags)?
            .expect("BitmapAnd/BitmapOr subplan list holds plan nodes");
        substates.push(state);
    }
    Ok(BitmapCombineState { substates })
}

/// `MultiExecProcNode` (execProcnode.c), bitmap arms only: every consumer in
/// core is a bitmap combiner or BitmapHeapScan.
pub fn multi_exec_bitmap_node<'mcx>(
    node: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<::tidbitmap::TIDBitmap<'mcx>> {
    stack_depth_core::check_stack_depth()?;
    crate::cfi()?;
    match node {
        PlanStateNode::Instrumented(w) => {
            let w = &mut **w;
            let idx = w.instr_idx as usize;
            ::instrument::instr_start_node(&mut estate.es_instrumentation[idx]);
            let (tbm, n_tuples) = match &mut w.inner {
                PlanStateNode::BitmapIndexScan(biss) => {
                    let mut tbm = ::tidbitmap::TIDBitmap::new(
                        estate.es_query_cxt,
                        init_small::globals::work_mem() as usize * 1024,
                    );
                    let n = ::nodebitmapindexscan::multi_exec_bitmap_index_scan_into(
                        biss, estate, &mut tbm,
                    )?;
                    (tbm, n)
                }
                inner => (multi_exec_bitmap_node(inner, estate)?, 0.0),
            };
            ::instrument::instr_stop_node(&mut estate.es_instrumentation[idx], n_tuples);
            Ok(tbm)
        }
        PlanStateNode::BitmapIndexScan(biss) => {
            ::nodebitmapindexscan::multi_exec_bitmap_index_scan(biss, estate)
        }
        // MultiExecBitmapAnd: intersect, stopping early on an empty result.
        PlanStateNode::BitmapAnd(bc) => {
            let mut result: Option<::tidbitmap::TIDBitmap<'mcx>> = None;
            for sub in bc.substates.iter_mut() {
                let subresult = multi_exec_bitmap_node(sub, estate)?;
                match result.as_mut() {
                    None => result = Some(subresult),
                    Some(r) => r.intersect(&subresult),
                }
                if result.as_ref().is_some_and(|r| r.is_empty()) {
                    break;
                }
            }
            // nodeBitmapAnd.c:160: elog(ERROR), never a panic.
            result.ok_or_else(|| Box::new(PgError::error("BitmapAnd doesn't support zero inputs")))
        }
        // MultiExecBitmapOr: BitmapIndexScan children add into the shared result (C's biss_result
        // hand-off).
        PlanStateNode::BitmapOr(bc) => {
            let mut result: Option<::tidbitmap::TIDBitmap<'mcx>> = None;
            for sub in bc.substates.iter_mut() {
                let (biss_child, instr_idx) = match sub {
                    PlanStateNode::BitmapIndexScan(biss) => (Some(biss), None),
                    PlanStateNode::Instrumented(w) => {
                        let w = &mut **w;
                        let idx = w.instr_idx;
                        match &mut w.inner {
                            PlanStateNode::BitmapIndexScan(biss) => (Some(biss), Some(idx)),
                            _ => (None, None),
                        }
                    }
                    _ => (None, None),
                };
                if let Some(biss) = biss_child {
                    let tbm = result.get_or_insert_with(|| {
                        ::tidbitmap::TIDBitmap::new(
                            estate.es_query_cxt,
                            init_small::globals::work_mem() as usize * 1024,
                        )
                    });
                    if let Some(idx) = instr_idx {
                        ::instrument::instr_start_node(
                            &mut estate.es_instrumentation[idx as usize],
                        );
                    }
                    let n = ::nodebitmapindexscan::multi_exec_bitmap_index_scan_into(
                        biss, estate, tbm,
                    )?;
                    if let Some(idx) = instr_idx {
                        ::instrument::instr_stop_node(
                            &mut estate.es_instrumentation[idx as usize],
                            n,
                        );
                    }
                } else {
                    let subresult = multi_exec_bitmap_node(sub, estate)?;
                    match result.as_mut() {
                        None => result = Some(subresult),
                        Some(r) => r.union(&subresult)?,
                    }
                }
            }
            // nodeBitmapOr.c:178: elog(ERROR), never a panic.
            result.ok_or_else(|| Box::new(PgError::error("BitmapOr doesn't support zero inputs")))
        }
        _ => panic!("MultiExecProcNode: node type does not produce a bitmap"),
    }
}
