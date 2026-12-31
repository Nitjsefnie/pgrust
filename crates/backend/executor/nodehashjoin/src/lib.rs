// nodeHashjoin.c serial state machine, all jointypes, single- and multi-batch.
#![allow(non_snake_case)]

mod close;
pub use close::*;
mod probe;
use probe::*;
mod init;
pub use init::*;

use std::rc::Rc;

use ::execexpr::{
    exec_build_hash32_from_exprs, exec_build_projection_info_subplans, exec_init_qual_subplans,
    exec_project, exec_qual, EvalSlots, ExprState,
};
use ::executils::{EStateData, EcxtId, ExecSlotId};
use ::mcx::{PgBox, PgVec};
use ::nodehash::{HashBuildInput, HashJoinTupleHdr, HashState, INVALID_SKEW_BUCKET_NO};
use ::types_error::{PgError, PgResult};
use ::types_nodes::plannodes::HashJoin;
use ::types_nodes::JoinType;
use ::types_slot::{TupleSlotKind, EXEC_FLAG_BACKWARD, EXEC_FLAG_MARK};
use ::types_tuple::TupleDescData;

pub fn init_seams() {}

const HJ_BUILD_HASHTABLE: u8 = 1;
const HJ_NEED_NEW_OUTER: u8 = 2;
const HJ_SCAN_BUCKET: u8 = 3;
const HJ_FILL_OUTER_TUPLE: u8 = 4;
const HJ_FILL_INNER_TUPLES: u8 = 5;
const HJ_NEED_NEW_BATCH: u8 = 6;

#[inline(always)]
fn cfi() -> PgResult<()> {
    if init_small::globals::InterruptPending() {
        return postgres_seams::check_for_interrupts::call();
    }
    Ok(())
}

pub trait HashJoinOuter<'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>;
    fn rescan(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()>;
}

pub struct HashJoinState<'mcx> {
    pub plan: &'mcx HashJoin<'mcx>,
    pub ps_ExprContext: EcxtId,
    pub ps_ResultTupleDesc: Option<Rc<TupleDescData<'static>>>,
    pub ps_ResultTupleSlot: ExecSlotId,
    proj: PgBox<'mcx, ExprState<'mcx>>,
    hashclauses: Option<PgBox<'mcx, ExprState<'mcx>>>,
    joinqual: Option<PgBox<'mcx, ExprState<'mcx>>>,
    otherqual: Option<PgBox<'mcx, ExprState<'mcx>>>,
    outer_hash_expr: PgBox<'mcx, ExprState<'mcx>>,
    js_single_match: bool,
    hj_fill_outer: bool,
    hj_fill_inner: bool,
    hj_NullInnerTupleSlot: Option<ExecSlotId>,
    hj_NullOuterTupleSlot: Option<ExecSlotId>,
    hj_OuterTupleSlot: ExecSlotId,
    /// C's `hj_FirstOuterTupleSlot`: the probe-side tuple fetched by the
    /// HJ_BUILD_HASHTABLE empty-outer check, stashed for later consumption
    /// by `get_outer_tuple` (ExecHashJoinOuterGetTuple).
    hj_FirstOuterTupleSlot: Option<ExecSlotId>,
    hj_JoinState: u8,
    hj_CurHashValue: u32,
    hj_CurBucketNo: u32,
    /// C `hj_CurSkewBucketNo`: the current outer tuple's skew bucket (INVALID_SKEW_BUCKET_NO when
    /// its hash value is not an outer MCV), and the skew-bucket cursor of the unmatched-inner scan.
    hj_CurSkewBucketNo: i32,
    hj_CurTuple: *mut HashJoinTupleHdr,
    hj_MatchedOuter: bool,
    hj_OuterNotEmpty: bool,
    outer_saved_scratch: PgVec<'mcx, u64>,
    inner_saved_scratch: PgVec<'mcx, u64>,
    hash_instr: Option<u32>,
    // InstrCountFiltered1/2 slot for this join node (nodeHashjoin.c).
    js_instr: Option<u32>,
}

/// `ExecHashJoin` (serial `ExecHashJoinImpl`).
pub fn exec_hash_join<'mcx, O, C>(
    node: &mut HashJoinState<'mcx>,
    outer: &mut O,
    hash_state: &mut HashState<'mcx>,
    hash_child: &mut C,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>>
where
    O: HashJoinOuter<'mcx>,
    C: HashBuildInput<'mcx>,
{
    loop {
        cfi()?;
        match node.hj_JoinState {
            HJ_BUILD_HASHTABLE => {
                debug_assert!(hash_state.table.is_none());
                // C HJ_BUILD_HASHTABLE prologue (nodeHashjoin.c): if the outer relation is
                // completely empty, and it's not a right/right-anti/full join (HJ_FILL_INNER), quit
                // without building the hash table.
                if node.hj_fill_inner {
                    // No chance to not build the hash table.
                    node.hj_FirstOuterTupleSlot = None;
                } else if node.hj_fill_outer
                    || (outer_plan_startup_cost(node) < hash_plan_total_cost(node)
                        && !node.hj_OuterNotEmpty)
                {
                    node.hj_FirstOuterTupleSlot = outer.exec_proc(estate)?;
                    if node.hj_FirstOuterTupleSlot.is_none() {
                        node.hj_OuterNotEmpty = false;
                        return Ok(None);
                    }
                    node.hj_OuterNotEmpty = true;
                } else {
                    node.hj_FirstOuterTupleSlot = None;
                }
                hash_state.table = Some(::nodehash::exec_hash_table_create(hash_state, estate)?);
                // MultiExecHash provides its own instrumentation (the Hash
                // node has no ExecProcNode wrapper).
                let instr = node.hash_instr.map(|ix| ix as usize);
                if let Some(ix) = instr {
                    ::instrument::instr_start_node(&mut estate.es_instrumentation[ix]);
                }
                hash_child.multi_exec(hash_state, estate)?;
                if let Some(ix) = instr {
                    let ntuples = hash_state
                        .table
                        .as_ref()
                        .expect("hash table built")
                        .total_tuples();
                    ::instrument::instr_stop_node(&mut estate.es_instrumentation[ix], ntuples);
                }
                let table = hash_state.table.as_mut().expect("hash table built");
                if table.total_tuples() == 0.0 && !node.hj_fill_outer {
                    return Ok(None);
                }
                table.nbatch_outstart = table.nbatch;
                node.hj_OuterNotEmpty = false;
                node.hj_JoinState = HJ_NEED_NEW_OUTER;
            }
            HJ_NEED_NEW_OUTER => {
                let Some(hashvalue) = get_outer_tuple(node, outer, hash_state, estate)? else {
                    if node.hj_fill_inner {
                        // ExecPrepHashTableForUnmatched.
                        node.hj_CurBucketNo = 0;
                        node.hj_CurSkewBucketNo = 0;
                        node.hj_CurTuple = core::ptr::null_mut();
                        node.hj_JoinState = HJ_FILL_INNER_TUPLES;
                    } else {
                        node.hj_JoinState = HJ_NEED_NEW_BATCH;
                    }
                    continue;
                };
                node.hj_MatchedOuter = false;
                node.hj_CurHashValue = hashvalue;
                let table = hash_state.table.as_ref().expect("hash table built");
                let (bucketno, batchno) = table.get_bucket_and_batch(hashvalue);
                node.hj_CurBucketNo = bucketno;
                node.hj_CurSkewBucketNo = table.get_skew_bucket(hashvalue);
                node.hj_CurTuple = core::ptr::null_mut();

                // The tuple might not belong to the current batch (where
                // "current batch" includes the skew buckets if any).
                if batchno != table.curbatch && node.hj_CurSkewBucketNo == INVALID_SKEW_BUCKET_NO {
                    // Postpone this outer tuple to its batch's file.
                    debug_assert!(batchno > table.curbatch);
                    let outer_id = estate
                        .ecxt(node.ps_ExprContext)
                        .ecxt_outertuple
                        .expect("outer tuple set");
                    let query_mcx = estate.es_query_cxt;
                    let (slot, scratch_mcx) =
                        estate.slot_and_per_tuple_mcx(outer_id, node.ps_ExprContext);
                    let fetched =
                        exectuples::exec_fetch_slot_minimal_tuple(slot, query_mcx, scratch_mcx)?;
                    let (ptr, t_len): (*const u8, u32) = match &fetched {
                        exectuples::FetchedMinimalTuple::Slot(m, _) => {
                            // SAFETY: live stored image; header read.
                            (m.as_ptr().cast_const().cast(), unsafe { m.as_ref().t_len })
                        }
                        exectuples::FetchedMinimalTuple::Copied(t) => (t.as_ptr(), t.t_len()),
                    };
                    // SAFETY: a minimal tuple image is t_len readable bytes.
                    let bytes = unsafe { core::slice::from_raw_parts(ptr, t_len as usize) };
                    let table = hash_state.table.as_mut().expect("hash table built");
                    ::nodehash::save_tuple(
                        &mut table.outer_batch_file[batchno as usize],
                        hashvalue,
                        bytes,
                        query_mcx,
                    )?;
                    continue;
                }
                node.hj_JoinState = HJ_SCAN_BUCKET;
            }
            HJ_SCAN_BUCKET => {
                let found = scan_hash_bucket(node, hash_state, estate)?;
                if !found {
                    node.hj_JoinState = HJ_FILL_OUTER_TUPLE;
                    continue;
                }
                // A right-semijoin needs only the first match per inner tuple.
                // SAFETY: hj_CurTuple just returned non-null by scan_hash_bucket.
                if node.plan.join.jointype == JoinType::JOIN_RIGHT_SEMI
                    && unsafe {
                        (*HashJoinTupleHdr::mintuple(node.hj_CurTuple).as_ptr()).has_match()
                    }
                {
                    continue;
                }
                let ecxt = node.ps_ExprContext;
                let inner_id = hash_state.hash_tuple_slot;
                let matched =
                    eval_probe_qual(node.joinqual.as_deref_mut(), ecxt, inner_id, estate)?;
                if matched {
                    node.hj_MatchedOuter = true;
                    // SAFETY: hj_CurTuple set by scan_hash_bucket this pass.
                    unsafe {
                        let mt = HashJoinTupleHdr::mintuple(node.hj_CurTuple).as_ptr();
                        if !(*mt).has_match() {
                            (*mt).set_match();
                        }
                    }
                    if node.plan.join.jointype == JoinType::JOIN_ANTI {
                        node.hj_JoinState = HJ_NEED_NEW_OUTER;
                        continue;
                    }
                    if node.js_single_match {
                        node.hj_JoinState = HJ_NEED_NEW_OUTER;
                    }
                    // RIGHT_ANTI emits nothing here but stays on this outer
                    // to keep marking inner matches.
                    if node.plan.join.jointype == JoinType::JOIN_RIGHT_ANTI {
                        continue;
                    }
                    let pass =
                        eval_probe_qual(node.otherqual.as_deref_mut(), ecxt, inner_id, estate)?;
                    if pass {
                        return Ok(Some(project_result(node, inner_id, estate)?));
                    }
                    estate.instr_count_filtered2(node.js_instr);
                } else {
                    estate.instr_count_filtered1(node.js_instr);
                }
            }
            HJ_FILL_OUTER_TUPLE => {
                node.hj_JoinState = HJ_NEED_NEW_OUTER;
                if !node.hj_MatchedOuter && node.hj_fill_outer {
                    let null_inner = node.hj_NullInnerTupleSlot.expect("null inner slot");
                    estate.ecxt_mut(node.ps_ExprContext).ecxt_innertuple = Some(null_inner);
                    let ecxt = node.ps_ExprContext;
                    let pass =
                        eval_probe_qual(node.otherqual.as_deref_mut(), ecxt, null_inner, estate)?;
                    if pass {
                        return Ok(Some(project_result(node, null_inner, estate)?));
                    }
                    estate.instr_count_filtered2(node.js_instr);
                }
            }
            HJ_FILL_INNER_TUPLES => {
                if !scan_hash_table_for_unmatched(node, hash_state, estate)? {
                    node.hj_JoinState = HJ_NEED_NEW_BATCH;
                    continue;
                }
                let null_outer = node.hj_NullOuterTupleSlot.expect("null outer slot");
                estate.ecxt_mut(node.ps_ExprContext).ecxt_outertuple = Some(null_outer);
                let ecxt = node.ps_ExprContext;
                let inner_id = hash_state.hash_tuple_slot;
                let pass = eval_probe_qual(node.otherqual.as_deref_mut(), ecxt, inner_id, estate)?;
                if pass {
                    return Ok(Some(project_result(node, inner_id, estate)?));
                }
                estate.instr_count_filtered2(node.js_instr);
            }
            HJ_NEED_NEW_BATCH => {
                if !new_batch(node, hash_state, estate)? {
                    return Ok(None);
                }
                node.hj_JoinState = HJ_NEED_NEW_OUTER;
            }
            other => types_error::elog_error!(
                "ExecHashJoin (nodeHashjoin.c): unrecognized state {other}"
            ),
        }
    }
}

/// `ExecHashJoinNewBatch`: false when no batches remain.
fn new_batch<'mcx>(
    node: &mut HashJoinState<'mcx>,
    hash_state: &mut HashState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<bool> {
    let table = hash_state.table.as_mut().expect("hash table built");
    let nbatch = table.nbatch;
    let mut curbatch = table.curbatch;

    if curbatch > 0 {
        if let Some(f) = table.outer_batch_file[curbatch as usize].take() {
            f.close()?;
        }
    } else {
        // We just finished the first batch: skew tuples are never needed again
        // (nodeHashjoin.c:1155).
        table.end_skew_after_first_batch();
    }

    // Skip batches empty on both sides.
    curbatch += 1;
    while curbatch < nbatch
        && (table.outer_batch_file[curbatch as usize].is_none()
            || table.inner_batch_file[curbatch as usize].is_none())
    {
        if table.outer_batch_file[curbatch as usize].is_some() && node.hj_fill_outer {
            break;
        }
        if table.inner_batch_file[curbatch as usize].is_some() && node.hj_fill_inner {
            break;
        }
        if table.inner_batch_file[curbatch as usize].is_some() && nbatch != table.nbatch_original {
            break;
        }
        if table.outer_batch_file[curbatch as usize].is_some() && nbatch != table.nbatch_outstart {
            break;
        }
        if let Some(f) = table.inner_batch_file[curbatch as usize].take() {
            f.close()?;
        }
        if let Some(f) = table.outer_batch_file[curbatch as usize].take() {
            f.close()?;
        }
        curbatch += 1;
    }

    if curbatch >= nbatch {
        return Ok(false);
    }
    table.curbatch = curbatch;
    table.reset(estate)?;

    let inner_file = hash_state
        .table
        .as_mut()
        .expect("hash table built")
        .inner_batch_file[curbatch as usize]
        .take();
    if let Some(mut inner_file) = inner_file {
        if inner_file.seek(0, 0, ::fd::buffile::SEEK_SET)? != 0 {
            types_error::elog_error!("could not rewind hash-join temporary file");
        }
        let hslot = hash_state.hash_tuple_slot;
        let ecxt = hash_state.ps_ExprContext;
        while let Some((hashvalue, tuple)) =
            ::nodehash::get_saved_tuple(&mut inner_file, &mut node.inner_saved_scratch)?
        {
            let mcx = estate.es_query_cxt;
            // SAFETY: the scratch image is live until the next get_saved_tuple,
            // and insert copies it out before that.
            unsafe {
                exectuples::exec_store_minimal_tuple_ptr(
                    &mut estate.es_tupleTable[hslot.0 as usize],
                    mcx,
                    tuple,
                )
            };
            hash_state
                .table
                .as_mut()
                .expect("hash table built")
                .insert(estate, hslot, ecxt, hashvalue)?;
        }
        inner_file.close()?;
    }

    let table = hash_state.table.as_mut().expect("hash table built");
    if let Some(f) = table.outer_batch_file[curbatch as usize].as_mut() {
        if f.seek(0, 0, ::fd::buffile::SEEK_SET)? != 0 {
            types_error::elog_error!("could not rewind hash-join temporary file");
        }
    }
    Ok(true)
}

// HJ_BUILD_HASHTABLE empty-outer gate operands: C compares
// `outerNode->plan->startup_cost < hashNode->ps.plan->total_cost`.
fn outer_plan_startup_cost(node: &HashJoinState<'_>) -> f64 {
    node.plan
        .join
        .plan
        .lefttree
        .expect("HashJoin without an outer plan")
        .as_plan()
        .expect("HashJoin outer is a plan node")
        .startup_cost
}

fn hash_plan_total_cost(node: &HashJoinState<'_>) -> f64 {
    node.plan
        .join
        .plan
        .righttree
        .expect("HashJoin without a Hash inner plan")
        .as_plan()
        .expect("HashJoin inner is a plan node")
        .total_cost
}

// Exempt: all released in exec_end_hash_join.
mcx::forget_safe_struct!(
    HashJoinState<'_> { plan, ps_ExprContext, ps_ResultTupleSlot,
        js_single_match, hj_fill_outer, hj_fill_inner, hj_NullInnerTupleSlot,
        hj_NullOuterTupleSlot, hj_JoinState, hj_CurHashValue, hj_CurBucketNo,
        hj_CurSkewBucketNo, hj_CurTuple, hj_MatchedOuter, hj_OuterNotEmpty, hj_OuterTupleSlot,
        hj_FirstOuterTupleSlot,
        outer_saved_scratch, inner_saved_scratch, hash_instr, js_instr;
        ps_ResultTupleDesc, proj, hashclauses, joinqual, otherqual,
        outer_hash_expr },
);
