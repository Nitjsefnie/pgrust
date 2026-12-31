//! The probe side: the next outer tuple and the bucket it meets (nodeHashjoin.c, nodeHash.c).

use super::*;

pub(super) fn scan_hash_table_for_unmatched<'mcx>(
    node: &mut HashJoinState<'mcx>,
    hash_state: &mut HashState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<bool> {
    let table = hash_state.table.as_ref().expect("hash table built");
    let nbuckets = table.nbuckets();
    let mut cur: *mut HashJoinTupleHdr = node.hj_CurTuple;
    loop {
        // SAFETY: chain headers live in the batch arena until reset.
        if !cur.is_null() {
            cur = unsafe { (*cur).next() };
        } else if node.hj_CurBucketNo < nbuckets {
            cur = table.bucket_head(node.hj_CurBucketNo);
            node.hj_CurBucketNo += 1;
        } else if node.hj_CurSkewBucketNo < table.n_skew_buckets() {
            let j = table.skew_bucket_num(node.hj_CurSkewBucketNo);
            cur = table.skew_bucket_head(j);
            node.hj_CurSkewBucketNo += 1;
        } else {
            // finished all buckets
            return Ok(false);
        }
        while !cur.is_null() {
            let (tuple, matched) = unsafe {
                let mt = HashJoinTupleHdr::mintuple(cur);
                (mt, (*mt.as_ptr()).has_match())
            };
            if !matched {
                let hslot = hash_state.hash_tuple_slot;
                let mcx = estate.es_query_cxt;
                // SAFETY: entry images live in the batch arena until reset.
                unsafe {
                    exectuples::exec_store_minimal_tuple_ptr(
                        &mut estate.es_tupleTable[hslot.0 as usize],
                        mcx,
                        tuple,
                    )
                };
                estate.ecxt_mut(node.ps_ExprContext).ecxt_innertuple = Some(hslot);
                estate.reset_expr_context(node.ps_ExprContext);
                node.hj_CurTuple = cur;
                return Ok(true);
            }
            cur = unsafe { (*cur).next() };
        }
        cfi()?;
    }
}

// ExecHashJoinOuterGetTuple: the plan child on the first pass, the outer batch file afterwards.
pub(super) fn get_outer_tuple<'mcx, O: HashJoinOuter<'mcx>>(
    node: &mut HashJoinState<'mcx>,
    outer: &mut O,
    hash_state: &mut HashState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<u32>> {
    let curbatch = hash_state
        .table
        .as_ref()
        .expect("hash table built")
        .curbatch;
    let ecxt = node.ps_ExprContext;
    if curbatch == 0 {
        let mut slot_id = match node.hj_FirstOuterTupleSlot.take() {
            Some(slot_id) => slot_id,
            None => {
                let Some(slot_id) = outer.exec_proc(estate)? else {
                    return Ok(None);
                };
                slot_id
            }
        };
        loop {
            {
                let e = estate.ecxt_mut(ecxt);
                e.reset();
                e.ecxt_outertuple = Some(slot_id);
            }
            let r = ::executils::exec_eval_expr_with_subplans_inner_slot(
                &mut node.outer_hash_expr,
                estate,
                ecxt,
                slot_id,
            )?;
            let h = (!r.isnull).then(|| r.value.as_u32());
            if let Some(h) = h {
                node.hj_OuterNotEmpty = true;
                return Ok(Some(h));
            }
            // A strict NULL key can never match: discard the tuple.
            let Some(next) = outer.exec_proc(estate)? else {
                return Ok(None);
            };
            slot_id = next;
        }
    } else {
        let table = hash_state.table.as_mut().expect("hash table built");
        // In outer-join cases the batch file can be empty.
        let Some(file) = table.outer_batch_file[curbatch as usize].as_mut() else {
            return Ok(None);
        };
        let Some((hashvalue, tuple)) =
            ::nodehash::get_saved_tuple(file, &mut node.outer_saved_scratch)?
        else {
            return Ok(None);
        };
        let mcx = estate.es_query_cxt;
        let oslot = node.hj_OuterTupleSlot;
        // SAFETY: the scratch image is live until the next saved-tuple read, which happens only
        // after this outer tuple is fully processed.
        unsafe {
            exectuples::exec_store_minimal_tuple_ptr(
                &mut estate.es_tupleTable[oslot.0 as usize],
                mcx,
                tuple,
            )
        };
        estate.reset_expr_context(ecxt);
        estate.ecxt_mut(ecxt).ecxt_outertuple = Some(oslot);
        Ok(Some(hashvalue))
    }
}

// ExecScanHashBucket: prefilter on hashvalue, recheck via ExecQual.
pub(super) fn scan_hash_bucket<'mcx>(
    node: &mut HashJoinState<'mcx>,
    hash_state: &mut HashState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<bool> {
    let table = hash_state.table.as_ref().expect("hash table built");
    let hashvalue = node.hj_CurHashValue;
    // SAFETY: chain headers live in the batch arena until reset (C's walk).
    let mut cur: *mut HashJoinTupleHdr = if !node.hj_CurTuple.is_null() {
        unsafe { (*node.hj_CurTuple).next() }
    } else if node.hj_CurSkewBucketNo != INVALID_SKEW_BUCKET_NO {
        table.skew_bucket_head(node.hj_CurSkewBucketNo)
    } else {
        table.bucket_head(node.hj_CurBucketNo)
    };

    if cur.is_null() {
        return Ok(false);
    }
    if node.hashclauses.as_deref().is_some_and(|q| q.has_subplan()) {
        return scan_hash_bucket_subplans(node, hash_state, estate, cur);
    }
    // Slot pair/ecxt/EvalSlots resolved once per probe row (C's shape).
    let hslot = hash_state.hash_tuple_slot;
    let mcx = estate.es_query_cxt;
    let ecxt = node.ps_ExprContext;
    let outer_id = estate
        .ecxt(ecxt)
        .ecxt_outertuple
        .expect("hashjoin outer tuple set");
    estate.ecxt_mut(ecxt).ecxt_innertuple = Some(hslot);
    // SubPlan-bearing hashclauses (C ExecQual on the HashJoinState) take the per-link driver path.
    if node.hashclauses.as_ref().is_some_and(|q| q.has_subplan()) {
        while !cur.is_null() {
            let hdr = unsafe { &*cur };
            if hdr.hashvalue() == hashvalue {
                let tuple = unsafe { HashJoinTupleHdr::mintuple(cur) };
                {
                    let inner = &mut estate.es_tupleTable[hslot.0 as usize];
                    // SAFETY: entry images live in the batch arena until reset.
                    unsafe { exectuples::exec_store_minimal_tuple_ptr(inner, mcx, tuple) };
                }
                if ::executils::exec_qual_with_subplans(
                    node.hashclauses.as_deref_mut(),
                    estate,
                    ecxt,
                )? {
                    node.hj_CurTuple = cur;
                    return Ok(true);
                }
            }
            cur = hdr.next();
        }
        return Ok(false);
    }
    let tbl = &mut estate.es_tupleTable[..];
    let [inner, outer] = tbl
        .get_disjoint_mut([hslot.0 as usize, outer_id.0 as usize])
        .expect("distinct in-range hashjoin slot ids");
    let mut slots = EvalSlots {
        scan: None,
        inner: Some(inner),
        outer: Some(outer),
    };

    while !cur.is_null() {
        // hashvalue-compare before tuple deref: 2 loads per non-matching link.
        let hdr = unsafe { &*cur };
        if hdr.hashvalue() == hashvalue {
            let tuple = unsafe { HashJoinTupleHdr::mintuple(cur) };
            let inner = slots.inner.as_deref_mut().expect("inner slot bound");
            // SAFETY: entry images live in the batch arena until reset.
            unsafe { exectuples::exec_store_minimal_tuple_ptr(inner, mcx, tuple) };
            if exec_qual(node.hashclauses.as_deref_mut(), &mut slots)? {
                node.hj_CurTuple = cur;
                return Ok(true);
            }
        }
        cur = hdr.next();
    }
    Ok(false)
}

#[cold]
pub(super) fn scan_hash_bucket_subplans<'mcx>(
    node: &mut HashJoinState<'mcx>,
    hash_state: &mut HashState<'mcx>,
    estate: &mut EStateData<'mcx>,
    mut cur: *mut HashJoinTupleHdr,
) -> PgResult<bool> {
    let hashvalue = node.hj_CurHashValue;
    let hslot = hash_state.hash_tuple_slot;
    let mcx = estate.es_query_cxt;
    let ecxt = node.ps_ExprContext;
    estate.ecxt_mut(ecxt).ecxt_innertuple = Some(hslot);
    while !cur.is_null() {
        // SAFETY: entry images live in the batch arena until reset.
        let hdr = unsafe { &*cur };
        if hdr.hashvalue() == hashvalue {
            let tuple = unsafe { HashJoinTupleHdr::mintuple(cur) };
            unsafe {
                exectuples::exec_store_minimal_tuple_ptr(
                    &mut estate.es_tupleTable[hslot.0 as usize],
                    mcx,
                    tuple,
                )
            };
            if ::executils::exec_qual_with_subplans(node.hashclauses.as_deref_mut(), estate, ecxt)?
            {
                node.hj_CurTuple = cur;
                return Ok(true);
            }
        }
        cur = hdr.next();
    }
    Ok(false)
}

#[inline(always)]
pub(super) fn eval_probe_qual<'mcx>(
    qual: Option<&mut ExprState<'mcx>>,
    ecxt: EcxtId,
    inner_id: ExecSlotId,
    estate: &mut EStateData<'mcx>,
) -> PgResult<bool> {
    if qual.is_none() {
        return Ok(true);
    }
    if qual
        .as_ref()
        .is_some_and(|q| q.has_subplan() || !q.param_exec_deps().is_empty())
    {
        estate.ecxt_mut(ecxt).ecxt_innertuple = Some(inner_id);
        return ::executils::exec_qual_with_subplans(qual, estate, ecxt);
    }
    with_probe_slots(ecxt, inner_id, estate, |slots| exec_qual(qual, slots))
}

// The outer/inner slot pair for qual eval, disjoint &mut of es_tupleTable.
pub(super) fn with_probe_slots<'mcx, R>(
    ecxt: EcxtId,
    inner_id: ExecSlotId,
    estate: &mut EStateData<'mcx>,
    f: impl FnOnce(&mut EvalSlots<'_, 'mcx>) -> PgResult<R>,
) -> PgResult<R> {
    let outer_id = estate
        .ecxt(ecxt)
        .ecxt_outertuple
        .expect("hashjoin outer tuple set");
    let table = &mut estate.es_tupleTable[..];
    let [inner, outer] = table
        .get_disjoint_mut([inner_id.0 as usize, outer_id.0 as usize])
        .expect("distinct in-range hashjoin slot ids");
    let mut slots = EvalSlots {
        scan: None,
        inner: Some(inner),
        outer: Some(outer),
    };
    f(&mut slots)
}

pub(super) fn project_result<'mcx>(
    node: &mut HashJoinState<'mcx>,
    inner_id: ExecSlotId,
    estate: &mut EStateData<'mcx>,
) -> PgResult<ExecSlotId> {
    if node.proj.has_subplan() || !node.proj.param_exec_deps().is_empty() {
        let ecxt = node.ps_ExprContext;
        estate.ecxt_mut(ecxt).ecxt_innertuple = Some(inner_id);
        let result_id = node.ps_ResultTupleSlot;
        ::executils::exec_project_with_subplans(&mut node.proj, estate, ecxt, result_id)?;
        return Ok(result_id);
    }
    let mcx = estate.es_query_cxt;
    let outer_id = estate
        .ecxt(node.ps_ExprContext)
        .ecxt_outertuple
        .expect("hashjoin outer tuple set");
    let result_id = node.ps_ResultTupleSlot;
    let table = &mut estate.es_tupleTable[..];
    let [inner, outer, result] = table
        .get_disjoint_mut([
            inner_id.0 as usize,
            outer_id.0 as usize,
            result_id.0 as usize,
        ])
        .expect("distinct in-range hashjoin slot ids");
    let mut slots = EvalSlots {
        scan: None,
        inner: Some(inner),
        outer: Some(outer),
    };
    exec_project(&mut node.proj, &mut slots, result, mcx)?;
    Ok(result_id)
}
