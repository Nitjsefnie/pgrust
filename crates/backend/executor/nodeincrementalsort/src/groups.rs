//! Groups of equal presorted keys (nodeIncrementalSort.c).

use super::*;

// ExecCopySlot(node->group_pivot, src): every pivot store follows the compare that read the old
// pivot (is_current_group) or replaces a pivot that was cleared/consumed by the batch it opened.
pub(super) fn set_group_pivot<'mcx>(
    node: &mut IncrementalSortState<'mcx>,
    src: &mut SlotData<'mcx>,
    src_mcx: Mcx<'mcx>,
) -> PgResult<()> {
    node.pivot_ctx
        .copy_slot(&mut node.group_pivot, src, src_mcx)
}

// Same, from the node's own transfer_tuple (disjoint fields).
pub(super) fn set_group_pivot_from_transfer<'mcx>(
    node: &mut IncrementalSortState<'mcx>,
    mcx: Mcx<'mcx>,
) -> PgResult<()> {
    node.pivot_ctx
        .copy_slot(&mut node.group_pivot, &mut node.transfer_tuple, mcx)
}

pub(super) unsafe fn prepare_presorted_cols<'mcx>(
    node: &mut IncrementalSortState<'mcx>,
    mcx: Mcx<'mcx>,
    per_tuple: Mcx<'_>,
) -> PgResult<()> {
    let plannode = node.plan;
    let n = plannode.nPresortedCols as usize;
    let mut keys = PgVec::new_in(mcx);
    for i in 0..n {
        let sortop = plannode.sort.sortOperators[i];
        let equality_op = lsyscache::amop::get_equality_op_for_ordering_op(sortop)?
            .map_or(0, |(equality_op, _)| equality_op);
        if equality_op == 0 {
            return Err(Box::new(PgError::error(format!(
                "missing equality operator for ordering operator {sortop}"
            ))));
        }
        let equality_func = lsyscache::get_opcode(equality_op)?;
        if equality_func == 0 {
            return Err(Box::new(PgError::error(format!(
                "missing function for operator {equality_op}"
            ))));
        }
        let flinfo = fmgr_core::fmgr_info(equality_func)?;
        keys.push(PresortedKeyData {
            attno: plannode.sort.sortColIdx[i],
            flinfo,
            collation: plannode.sort.collations[i],
        });
    }
    node.presorted = Some(PresortedKeys {
        keys,
        per_tuple: NonNull::from(per_tuple.context()),
    });
    Ok(())
}

// isCurrentGroup: compare from the last presorted column backwards.
pub(super) fn is_current_group<'a, 'mcx>(
    presorted: &mut PresortedKeys<'mcx>,
    pivot: &'a mut SlotData<'mcx>,
    tuple: &'a mut SlotData<'mcx>,
) -> PgResult<bool> {
    // SAFETY: prepare_presorted_cols's contract — the armed context is live for the node's whole
    // life.
    let mcx = unsafe { presorted.per_tuple.as_ref() }.mcx();
    for key in presorted.keys.iter_mut().rev() {
        let mut isnull_a = false;
        let mut isnull_b = false;
        let datum_a = exectuples::slot_getattr(pivot, key.attno as i32, &mut isnull_a);
        let datum_b = exectuples::slot_getattr(tuple, key.attno as i32, &mut isnull_b);
        if isnull_a || isnull_b {
            if isnull_a == isnull_b {
                continue;
            }
            return Ok(false);
        }
        let result = ::types_fmgr::function_call2_coll_in(
            &mut key.flinfo,
            key.collation,
            mcx,
            datum_a,
            datum_b,
        )?;
        if !result.as_bool() {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn fullsort_opts(bounded: bool) -> i32 {
    if bounded {
        TUPLESORT_ALLOWBOUNDED
    } else {
        TUPLESORT_NONE
    }
}

pub(super) fn record_group(
    estate: &mut EStateData<'_>,
    plan_node_id: i32,
    prefix: bool,
    ts: &mut Tuplesort,
) {
    let stats = ts.get_stats();
    let vec = &mut estate.es_incsort_instrumentation;
    let idx = match vec.iter().position(|(i, _)| *i == plan_node_id) {
        Some(i) => i,
        None => {
            vec.push((plan_node_id, IncrementalSortInfo::default()));
            vec.len() - 1
        }
    };
    let info = &mut vec[idx].1;
    if prefix {
        info.prefixsortGroupInfo.record(&stats);
    } else {
        info.fullsortGroupInfo.record(&stats);
    }
}

// switchToPresortedPrefixMode.
pub(super) fn switch_to_presorted_prefix_mode<'mcx>(
    node: &mut IncrementalSortState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    let mcx = estate.es_query_cxt;
    let dir = estate.es_direction;
    let plan = node.plan;
    let n_presorted = plan.nPresortedCols as usize;

    match &mut node.prefixsort_state {
        None => {
            // Prefix columns are all equal within a group; sort only the rest.
            node.prefixsort_state = Some(Tuplesort::begin_heap(
                node.outer_desc
                    .clone()
                    .expect("incremental sort already ended"),
                &plan.sort.sortColIdx[n_presorted..],
                &plan.sort.sortOperators[n_presorted..],
                &plan.sort.collations[n_presorted..],
                &plan.sort.nullsFirst[n_presorted..],
                init_small::globals::work_mem(),
                fullsort_opts(node.bounded),
            )?);
        }
        Some(ts) => ts.reset()?,
    }
    if node.bounded {
        node.prefixsort_state
            .as_mut()
            .unwrap()
            .set_bound(node.bound - node.bound_done);
    }

    let mut n_tuples: i64 = 0;
    while n_tuples < node.n_fullsort_remaining {
        if n_tuples == 0 && !node.transfer_tuple.base().is_empty() {
            // A carried-over tuple opens the next batch and is its pivot.
            node.prefixsort_state
                .as_mut()
                .unwrap()
                .puttupleslot(&mut node.transfer_tuple, mcx)?;
            set_group_pivot_from_transfer(node, mcx)?;
        } else {
            let got = node.fullsort_state.as_mut().unwrap().gettupleslot(
                ScanDirectionIsForward(dir),
                false,
                &mut node.transfer_tuple,
                mcx,
            )?;
            debug_assert!(got);
            if node.group_pivot.base().is_empty() {
                set_group_pivot_from_transfer(node, mcx)?;
            }
            let matched = is_current_group(
                node.presorted.as_mut().expect("presorted keys prepared"),
                &mut node.group_pivot,
                &mut node.transfer_tuple,
            )?;
            estate.reset_expr_context(node.ps_ExprContext);
            if matched {
                node.prefixsort_state
                    .as_mut()
                    .unwrap()
                    .puttupleslot(&mut node.transfer_tuple, mcx)?;
            } else {
                // transfer_tuple carries the group opener into the next batch.
                node.pivot_ctx.clear_slot(&mut node.group_pivot);
                break;
            }
        }
        n_tuples += 1;
    }

    node.n_fullsort_remaining -= n_tuples;

    if node.n_fullsort_remaining == 0 {
        set_group_pivot_from_transfer(node, mcx)?;
        node.execution_status = ExecStatus::LoadPrefixsort;
        exectuples::exec_clear_tuple(&mut node.transfer_tuple, mcx);
    } else {
        let ts = node.prefixsort_state.as_mut().unwrap();
        ts.performsort()?;
        record_group(
            estate,
            plan.sort.plan.plan_node_id,
            true,
            node.prefixsort_state.as_mut().unwrap(),
        );
        if node.bounded {
            node.bound_done = node.bound.min(node.bound_done + n_tuples);
        }
        node.execution_status = ExecStatus::ReadPrefixsort;
    }
    Ok(())
}
