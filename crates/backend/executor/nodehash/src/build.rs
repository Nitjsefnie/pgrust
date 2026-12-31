//! The build side: one Hash node read into its table (nodeHash.c, MultiExecHash).

use super::*;

impl<'mcx> HashState<'mcx> {
    /// Hash a build-side tuple bound as the inner slot (shared insert path).
    pub fn eval_build_hash(
        &mut self,
        estate: &mut EStateData<'mcx>,
        slot_id: ExecSlotId,
    ) -> PgResult<Option<u32>> {
        estate.reset_expr_context(self.ps_ExprContext);
        estate.ecxt_mut(self.ps_ExprContext).ecxt_outertuple = Some(slot_id);
        let r = ::executils::exec_eval_expr_with_subplans_inner_slot(
            &mut self.hash_expr,
            estate,
            self.ps_ExprContext,
            slot_id,
        )?;
        Ok(if r.isnull {
            None
        } else {
            Some(r.value.as_u32())
        })
    }
}

/// `ExecInitHash`.
#[allow(clippy::too_many_arguments)]
pub fn exec_init_hash<'mcx>(
    node: &'mcx Hash<'mcx>,
    estate: &mut EStateData<'mcx>,
    inner_desc: Rc<TupleDescData<'static>>,
    inner_hashfn_oids: &[Oid],
    outer_hashfn_oids: &[Oid],
    collations: &[Oid],
    hash_strict: &[bool],
    keep_nulls: bool,
) -> PgResult<HashState<'mcx>> {
    let mcx = estate.es_query_cxt;
    let params = estate.param_bind();
    let hash_expr = ::executils::with_subplan_compile_env(estate, |env| {
        exec_build_hash32_from_exprs(
            mcx,
            &inner_desc,
            &node.hashkeys,
            inner_hashfn_oids,
            collations,
            hash_strict,
            keep_nulls,
            0,
            params,
            env,
        )
    })?;
    let hash_tuple_slot =
        estate.exec_init_extra_tuple_slot(Some(inner_desc.clone()), TupleSlotKind::MinimalTuple);
    let ps_ExprContext = estate.exec_assign_expr_context();

    let child = node
        .plan
        .lefttree
        .expect("Hash without an outer plan")
        .as_plan()
        .expect("Hash outer is a plan node");
    let ntuples_est = if node.plan.parallel_aware {
        node.rows_total
    } else {
        child.plan_rows
    };

    Ok(HashState {
        hash_expr,
        table: None,
        hash_tuple_slot,
        ps_ExprContext,
        ntuples_est,
        tupwidth: child.plan_width,
        inner_desc: Some(inner_desc),
        use_skew: node.skewTable != InvalidOid,
        skew_table: node.skewTable,
        skew_column: node.skewColumn,
        skew_inherit: node.skewInherit,
        // nodeHashjoin.c:900: set up the skew table hash function while the
        // first key's outer hash function oid is at hand.
        skew_hashfn: if node.skewTable != InvalidOid {
            Some((outer_hashfn_oids[0], collations[0]))
        } else {
            None
        },
    })
}

/// `ExecHashTableCreate`.
pub fn exec_hash_table_create<'mcx>(
    hs: &HashState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<HashJoinTable<'mcx>> {
    let mcx = estate.es_query_cxt;
    let (nbuckets, nbatch, num_skew_mcvs, space_allowed) =
        exec_choose_hash_table_size_full(hs.ntuples_est, hs.tupwidth, hs.use_skew, false, 0);
    let form_plan = hs
        .inner_desc
        .as_ref()
        .and_then(|d| MinimalFormPlan::try_new(d));
    let mut table = HashJoinTable::create(mcx, estate, nbuckets, nbatch, space_allowed, form_plan)?;
    // Skew optimization only pays with more than one batch (nodeHash.c:633).
    if nbatch > 1 {
        exec_hash_build_skew_hash(hs, &mut table, mcx, num_skew_mcvs)?;
    }
    Ok(table)
}

#[inline(always)]
pub(super) fn hash_insert_slot<'mcx>(
    hs: &mut HashState<'mcx>,
    estate: &mut EStateData<'mcx>,
    slot_id: ExecSlotId,
) -> PgResult<()> {
    let Some(hashvalue) = hs.eval_build_hash(estate, slot_id)? else {
        return Ok(());
    };
    let ecxt = hs.ps_ExprContext;
    let table = hs.table.as_mut().expect("hash table created");
    // nodeHash.c:181-193: an outer-MCV hash value goes to its skew bucket.
    let bucket_number = table.get_skew_bucket(hashvalue);
    if bucket_number != INVALID_SKEW_BUCKET_NO {
        table.skew_table_insert(estate, slot_id, hashvalue, bucket_number)?;
        table.skew_tuples += 1.0;
    } else {
        table.insert(estate, slot_id, ecxt, hashvalue)?;
    }
    table.total_tuples += 1.0;
    Ok(())
}

/// `MultiExecHash`/`MultiExecPrivateHash`.
pub fn multi_exec_hash<'mcx, C: HashBuildInput<'mcx>>(
    hs: &mut HashState<'mcx>,
    child: &mut C,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    let mcx = estate.es_query_cxt;
    debug_assert!(hs.table.is_some(), "table created in HJ_BUILD_HASHTABLE");
    while let Some(slot_id) = child.exec_proc(estate)? {
        hash_insert_slot(hs, estate, slot_id)?;
    }
    hs.table
        .as_mut()
        .expect("hash table created")
        .finish_build(mcx)?;
    Ok(())
}
