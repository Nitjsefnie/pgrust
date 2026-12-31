//! A set operation over two sorted inputs (nodeSetOp.c).

use super::*;

pub(super) enum SortedStep {
    Done,
    Skip,
    Emit(i64, i64),
}

// setop_retrieve_sorted (nodeSetOp.c).
pub(super) fn setop_retrieve_sorted<'mcx, FO, FI>(
    node: &mut SetOpState<'mcx>,
    estate: &mut EStateData<'mcx>,
    fetch_outer: &mut FO,
    fetch_inner: &mut FI,
) -> PgResult<Option<ExecSlotId>>
where
    FO: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
    FI: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
{
    let mcx = estate.es_query_cxt;
    {
        let StrategyState::Sorted(st) = &mut node.strategy else {
            unreachable!()
        };
        if st.need_init {
            st.need_init = false;
            st.left.next = fetch_outer(estate)?;
            if st.left.next.is_none() {
                node.setop_done = true;
                return Ok(None);
            }
            st.right.next = fetch_inner(estate)?;
            st.left.need_group = true;
            st.right.need_group = true;
        }
    }

    while !node.setop_done {
        let step = {
            let StrategyState::Sorted(st) = &mut node.strategy else {
                unreachable!()
            };
            let SortedState {
                sort_keys,
                left,
                right,
                ..
            } = st;
            if left.need_group {
                setop_load_group(left, sort_keys, estate, fetch_outer)?;
            }
            if left.num_tuples == 0 {
                SortedStep::Done
            } else {
                if right.need_group {
                    setop_load_group(right, sort_keys, estate, fetch_inner)?;
                }
                let cmpresult = if right.num_tuples == 0 {
                    -1
                } else {
                    setop_compare_slots(mcx, &mut left.first_slot, &mut right.first_slot, sort_keys)
                };
                if cmpresult < 0 {
                    left.need_group = true;
                    SortedStep::Emit(left.num_tuples, 0)
                } else if cmpresult == 0 {
                    left.need_group = true;
                    right.need_group = true;
                    SortedStep::Emit(left.num_tuples, right.num_tuples)
                } else {
                    right.need_group = true;
                    SortedStep::Skip
                }
            }
        };
        match step {
            SortedStep::Done => {
                node.setop_done = true;
                break;
            }
            SortedStep::Skip => continue,
            SortedStep::Emit(num_left, num_right) => {
                node.num_output = set_output_count(node.plan.cmd, num_left, num_right);
                if node.num_output > 0 {
                    node.num_output -= 1;
                    let result_id = node.ps_ResultTupleSlot;
                    let StrategyState::Sorted(st) = &mut node.strategy else {
                        unreachable!()
                    };
                    emit_group_tuple(&mut st.left.first_slot, result_id, estate)?;
                    return Ok(Some(result_id));
                }
            }
        }
    }

    exectuples::exec_clear_tuple(estate.slot_mut(node.ps_ResultTupleSlot), mcx);
    Ok(None)
}

// setop_load_group (nodeSetOp.c): on entry input.next holds the first tuple
// of the next group (None = exhausted); the invariant holds on exit.
pub(super) fn setop_load_group<'mcx, F>(
    input: &mut PerInput<'mcx>,
    sort_keys: &[SortSupport],
    estate: &mut EStateData<'mcx>,
    fetch: &mut F,
) -> PgResult<()>
where
    F: FnMut(&mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>,
{
    input.need_group = false;
    let mcx = estate.es_query_cxt;
    let Some(next_id) = input.next else {
        exectuples::exec_clear_tuple(&mut input.first_slot, mcx);
        input.num_tuples = 0;
        return Ok(());
    };
    exectuples::exec_copy_slot(&mut input.first_slot, estate.slot_mut(next_id), mcx, mcx)?;
    input.num_tuples = 1;
    loop {
        input.next = fetch(estate)?;
        let Some(id) = input.next else { break };
        let cmpresult =
            setop_compare_slots(mcx, &mut input.first_slot, estate.slot_mut(id), sort_keys);
        debug_assert!(cmpresult <= 0, "SetOp input is mis-sorted");
        if cmpresult != 0 {
            break;
        }
        input.num_tuples += 1;
    }
    Ok(())
}

// setop_compare_slots (nodeSetOp.c); NULLs compare equal within a key.
// mcx feeds the comparison-shim arm (fmgr comparators, e.g. range_cmp).
pub(super) fn setop_compare_slots(
    mcx: ::mcx::Mcx<'_>,
    s1: &mut SlotData<'_>,
    s2: &mut SlotData<'_>,
    sort_keys: &[SortSupport],
) -> i32 {
    exectuples::slot_getallattrs(s1);
    exectuples::slot_getallattrs(s2);
    let b1 = s1.base();
    let b2 = s2.base();
    for key in sort_keys {
        let a = (key.ssup_attno - 1) as usize;
        let compare = apply_sort_comparator_in(
            mcx,
            b1.tts_values[a],
            b1.tts_isnull[a],
            b2.tts_values[a],
            b2.tts_isnull[a],
            key,
        );
        if compare != 0 {
            return compare;
        }
    }
    0
}
