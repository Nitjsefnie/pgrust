//! ExecInitMemoize (nodeMemoize.c).

use super::*;

/// `ExecEstimateCacheEntryOverheadBytes` (nodeMemoize.c), C LP64 sizes.
pub fn exec_estimate_cache_entry_overhead_bytes(ntuples: f64) -> f64 {
    (SIZEOF_MEMOIZE_ENTRY + SIZEOF_MEMOIZE_KEY) as f64 + SIZEOF_MEMOIZE_TUPLE as f64 * ntuples
}

// Droppy context inside a no-drop arena: the query context's reset callback is its destructor
// (docs/no-drop.md.
pub(super) fn make_table_ctx(mcx: Mcx<'_>) -> PgResult<NonNull<MemoryContext>> {
    let layout = Layout::new::<MemoryContext>();
    let raw = mcx.allocate(layout).map_err(|_| mcx.oom(layout.size()))?;
    let p: NonNull<MemoryContext> = raw.cast();
    // SAFETY: fresh allocation of the exact layout.
    unsafe { p.write(mcx.context().new_child("MemoizeHashTable")) };
    // SAFETY: fires exactly once, before the arena bytes are reclaimed.
    mcx.context()
        .register_reset_callback(move || unsafe { core::ptr::drop_in_place(p.as_ptr()) });
    Ok(p)
}

pub fn child_eflags(eflags: i32) -> i32 {
    eflags
}

pub fn exec_init_memoize<'mcx>(
    node: &'mcx Memoize<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
    result_desc: Rc<TupleDescData<'static>>,
    hashkeydesc: Rc<TupleDescData<'static>>,
) -> PgResult<MemoizeState<'mcx>> {
    debug_assert!(eflags & (EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK) == 0);
    let mcx = estate.es_query_cxt;
    let nkeys = node.numKeys as usize;
    debug_assert!(nkeys > 0 && nkeys == node.param_exprs.len());

    let ps_ExprContext = estate.exec_assign_expr_context();
    let ps_ResultTupleSlot =
        estate.exec_init_extra_tuple_slot(Some(result_desc.clone()), TupleSlotKind::MinimalTuple);

    let tableslot = exectuples::make_tuple_table_slot(
        mcx,
        TupleSlotKind::MinimalTuple,
        Some(hashkeydesc.clone()),
    );
    let probeslot =
        exectuples::make_tuple_table_slot(mcx, TupleSlotKind::Virtual, Some(hashkeydesc.clone()));

    let params = estate.param_bind();
    // Droppy elements: released in exec_end_memoize (windowagg argstates precedent), so the no-drop
    // vec ctors don't apply.
    let mut param_exprs: PgVec<'mcx, KeyExpr<'mcx>> = PgVec::new_in(mcx);
    for expr in &node.param_exprs {
        match expr
            .as_param()
            .filter(|p| p.paramkind == ParamKind::PARAM_EXEC)
        {
            Some(p) => param_exprs.push(KeyExpr::Param(p.paramid as u32)),
            None => param_exprs.push(KeyExpr::Expr(
                ::executils::with_subplan_compile_env(estate, |env| {
                    execexpr::exec_init_expr_subplans(mcx, Some(expr), params, env)
                })?
                .expect("cache key expr"),
            )),
        }
    }

    let mut key_attrs: PgVec<'mcx, KeyAttr> = ::mcx::vec_with_capacity_in(mcx, nkeys)?;
    for i in 0..nkeys {
        let att = hashkeydesc.attr(i);
        key_attrs.push(KeyAttr {
            byval: att.attbyval,
            len: att.attlen,
        });
    }

    let mut hashfns: PgVec<'mcx, Oid> = ::mcx::vec_with_capacity_in(mcx, nkeys)?;
    let mut eqfns: PgVec<'mcx, Oid> = ::mcx::vec_with_capacity_in(mcx, nkeys)?;
    let mut cols: PgVec<'mcx, i16> = ::mcx::vec_with_capacity_in(mcx, nkeys)?;
    for (i, &hashop) in node.hashOperators.iter().enumerate() {
        let Some((left_hashfn, _)) = lsyscache::get_op_hash_functions(hashop)? else {
            return Err(no_hash_function(hashop));
        };
        hashfns.push(left_hashfn);
        eqfns.push(lsyscache::get_opcode(hashop)?);
        cols.push(i as i16 + 1);
    }
    // C ExecInitMemoize (nodeMemoize.c:1027): ExecBuildParamSetEqual over the hash-key descriptor,
    // compared in forward column order.
    let eq_expr = execexpr::exec_build_param_set_equal(mcx, &hashkeydesc, &eqfns, node.collations)?;
    let mut kernel = ProbeKernel::Expr;
    let hash_expr = if node.binary_mode {
        if nkeys == 1 && key_attrs[0].byval {
            kernel = ProbeKernel::ByvalImage;
        }
        None
    } else {
        let hash_expr = execexpr::exec_build_hash32_from_attrs(
            mcx,
            &hashkeydesc,
            &hashfns,
            node.collations,
            &cols,
            0,
        )?;
        kernel = ProbeKernel::select(nkeys, &hashfns, &eqfns);
        Some(hash_expr)
    };
    let eq_expr = Some(eq_expr);

    Ok(MemoizeState {
        plan: node,
        ps_ExprContext,
        ps_ResultTupleDesc: Some(result_desc),
        ps_ResultTupleSlot,
        mstatus: MemoStatus::CacheLookup,
        nkeys,
        tableslot,
        probeslot,
        param_exprs,
        hash_expr,
        eq_expr,
        key_attrs,
        kernel,
        binary_mode: node.binary_mode,
        singlerow: node.singlerow,
        entries: PgVec::new_in(mcx),
        free_slots: PgVec::new_in(mcx),
        hashtab: hashbrown::HashTable::new(),
        built: false,
        lru_head: INVALID,
        lru_tail: INVALID,
        table_ctx: make_table_ctx(mcx)?,
        result_ctx: RetainedTupleCtx::new(mcx, "Memoize result tuple")?,
        mem_used: 0,
        mem_limit: nodehash::get_hash_memory_limit() as u64,
        entry: INVALID,
        last_tuple: None,
        stats: MemoizeInstrumentation::default(),
    })
}

#[track_caller]
#[cold]
#[inline(never)]
pub(super) fn no_hash_function(hashop: Oid) -> Box<PgError> {
    Box::new(PgError::error(format!(
        "could not find hash function for hash operator {hashop}"
    )))
}

// SAFETY contract: the holder outlives the state (query-context reset
// callback drops it after the plan tree is dead).
pub(super) fn table_mcx<'a>(ctx: NonNull<MemoryContext>) -> Mcx<'a> {
    unsafe { ctx.as_ref() }.mcx()
}
