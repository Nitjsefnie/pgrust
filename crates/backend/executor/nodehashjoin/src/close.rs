//! The end, the shutdown and the rescan of a hash join (nodeHashjoin.c).

use super::*;

/// `ExecEndHashJoin`.
pub fn exec_end_hash_join<'mcx>(
    node: &mut HashJoinState<'mcx>,
    hash_state: &mut HashState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    accum_instrumentation(node, hash_state, estate);
    if let Some(table) = hash_state.table.as_mut() {
        table.destroy(estate)?;
        hash_state.table = None;
    }
    node.hashclauses = None;
    node.joinqual = None;
    node.otherqual = None;
    node.proj.release_frames();
    node.outer_hash_expr.release_frames();
    node.ps_ResultTupleDesc = None;
    ::nodehash::exec_end_hash(hash_state);
    Ok(())
}

/// `ExecShutdownHash`: EXPLAIN reads the table's counters after it.
pub fn exec_shutdown_hash_join<'mcx>(
    node: &HashJoinState<'mcx>,
    hash_state: &mut HashState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    accum_instrumentation(node, hash_state, estate);
    Ok(())
}

pub(super) fn accum_instrumentation<'mcx>(
    node: &HashJoinState<'mcx>,
    hash_state: &HashState<'mcx>,
    estate: &mut EStateData<'mcx>,
) {
    if estate.es_instrument == 0 {
        return;
    }
    let Some(table) = hash_state.table.as_ref() else {
        return;
    };
    accum_hash_instr(node, table.instrumentation(), estate);
}

pub(super) fn accum_hash_instr<'mcx>(
    node: &HashJoinState<'mcx>,
    hi: ::types_core::instrument::HashInstrumentation,
    estate: &mut EStateData<'mcx>,
) {
    let hash_plan_id = node
        .plan
        .join
        .plan
        .righttree
        .expect("HashJoin has a Hash inner plan")
        .as_hash()
        .expect("HashJoin inner is a Hash node")
        .plan
        .plan_node_id;
    if let Some((_, slot)) = estate
        .es_hash_instrumentation
        .iter_mut()
        .find(|(id, _)| *id == hash_plan_id)
    {
        slot.accum(&hi);
    } else {
        estate.es_hash_instrumentation.push((hash_plan_id, hi));
    }
}

/// ExecReScanHashJoin (nodeHashjoin.c), inner-chgParam-nonnull arm: the
/// build side changed, so the table must be rebuilt.
pub fn exec_rescan_hash_join_chg<'mcx>(
    node: &mut HashJoinState<'mcx>,
    hash_state: &mut HashState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    if hash_state.table.is_some() {
        accum_instrumentation(node, hash_state, estate);
        hash_state
            .table
            .as_mut()
            .expect("just checked")
            .destroy(estate)?;
        hash_state.table = None;
    }
    end_hash_instr_loop(node, estate);
    node.hj_JoinState = HJ_BUILD_HASHTABLE;
    node.hj_CurHashValue = 0;
    node.hj_CurBucketNo = 0;
    node.hj_CurSkewBucketNo = INVALID_SKEW_BUCKET_NO;
    node.hj_CurTuple = core::ptr::null_mut();
    node.hj_MatchedOuter = false;
    node.hj_FirstOuterTupleSlot = None;
    Ok(())
}

/// Multi-batch rescan destroys the table, so the caller must rescan the Hash
/// child subtree too (C's `ExecReScan(innerPlan)`).
#[derive(PartialEq, Eq)]
pub enum RescanInner {
    Keep,
    Rescan,
}

// Rescanning the Hash child does not close the Hash node's instrumentation cycle.
pub(super) fn end_hash_instr_loop(node: &HashJoinState<'_>, estate: &mut EStateData<'_>) {
    if let Some(ix) = node.hash_instr {
        ::instrument::instr_end_loop(&mut estate.es_instrumentation[ix as usize]);
    }
}

/// `ExecReScanHashJoin`.
pub fn exec_rescan_hash_join<'mcx>(
    node: &mut HashJoinState<'mcx>,
    hash_state: &mut HashState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<RescanInner> {
    let mut rescan_inner = RescanInner::Keep;
    if hash_state.table.is_some() {
        if hash_state.table.as_ref().expect("just checked").nbatch == 1 {
            let table = hash_state.table.as_mut().expect("just checked");
            if node.hj_fill_inner || node.plan.join.jointype == JoinType::JOIN_RIGHT_SEMI {
                table.reset_match_flags();
            }
            node.hj_OuterNotEmpty = false;
            node.hj_JoinState = HJ_NEED_NEW_OUTER;
        } else {
            accum_instrumentation(node, hash_state, estate);
            hash_state
                .table
                .as_mut()
                .expect("just checked")
                .destroy(estate)?;
            hash_state.table = None;
            node.hj_JoinState = HJ_BUILD_HASHTABLE;
            end_hash_instr_loop(node, estate);
            rescan_inner = RescanInner::Rescan;
        }
    }
    node.hj_CurHashValue = 0;
    node.hj_CurBucketNo = 0;
    node.hj_CurSkewBucketNo = INVALID_SKEW_BUCKET_NO;
    node.hj_CurTuple = core::ptr::null_mut();
    node.hj_MatchedOuter = false;
    node.hj_FirstOuterTupleSlot = None;
    Ok(rescan_inner)
}
