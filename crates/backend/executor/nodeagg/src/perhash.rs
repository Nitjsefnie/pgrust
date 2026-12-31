//! The hash tables at the start, and how large they may grow (nodeAgg.c).

use super::*;

// find_cols (nodeAgg.c): outer columns referenced outside aggregate args.
pub(super) fn collect_base_var_cols(node: Node<'_>, out: &mut PgVec<'_, bool>) {
    match node.node_tag() {
        NodeTag::T_Var => {
            let v = node.as_var().unwrap();
            assert!(v.varattno >= 1 && (v.varattno as usize) <= out.len());
            out[(v.varattno - 1) as usize] = true;
        }
        NodeTag::T_Const | NodeTag::T_Aggref | NodeTag::T_GroupingFunc => {}
        NodeTag::T_TargetEntry => collect_base_var_cols(node.as_target_entry().unwrap().expr, out),
        NodeTag::T_FuncExpr => {
            for a in node.as_func_expr().unwrap().args.iter() {
                collect_base_var_cols(a, out);
            }
        }
        NodeTag::T_OpExpr => {
            for a in node.as_op_expr().unwrap().args.iter() {
                collect_base_var_cols(a, out);
            }
        }
        NodeTag::T_NullIfExpr => {
            for a in node.as_null_if_expr().unwrap().args.iter() {
                collect_base_var_cols(a, out);
            }
        }
        NodeTag::T_Param
        | NodeTag::T_CaseTestExpr
        | NodeTag::T_SQLValueFunction
        | NodeTag::T_NextValueExpr
        | NodeTag::T_CoerceToDomainValue => {}
        NodeTag::T_RelabelType => collect_base_var_cols(node.as_relabel_type().unwrap().arg, out),
        NodeTag::T_CoerceViaIO => collect_base_var_cols(node.as_coerce_via_io().unwrap().arg, out),
        NodeTag::T_ArrayCoerceExpr => {
            let a = node.as_array_coerce_expr().unwrap();
            collect_base_var_cols(a.arg, out);
            if let Some(e) = a.elemexpr {
                collect_base_var_cols(e, out);
            }
        }
        NodeTag::T_ConvertRowtypeExpr => {
            collect_base_var_cols(node.as_convert_rowtype_expr().unwrap().arg, out)
        }
        NodeTag::T_CoerceToDomain => {
            collect_base_var_cols(node.as_coerce_to_domain().unwrap().arg, out)
        }
        NodeTag::T_BoolExpr => {
            for a in node.as_bool_expr().unwrap().args.iter() {
                collect_base_var_cols(a, out);
            }
        }
        NodeTag::T_NullTest => {
            if let Some(a) = node.as_null_test().unwrap().arg {
                collect_base_var_cols(a, out);
            }
        }
        NodeTag::T_BooleanTest => {
            if let Some(a) = node.as_boolean_test().unwrap().arg {
                collect_base_var_cols(a, out);
            }
        }
        NodeTag::T_DistinctExpr => {
            for a in node.as_distinct_expr().unwrap().args.iter() {
                collect_base_var_cols(a, out);
            }
        }
        NodeTag::T_ScalarArrayOpExpr => {
            for a in node.as_scalar_array_op_expr().unwrap().args.iter() {
                collect_base_var_cols(a, out);
            }
        }
        NodeTag::T_ArrayExpr => {
            for e in node.as_array_expr().unwrap().elements.iter() {
                collect_base_var_cols(e, out);
            }
        }
        NodeTag::T_RowExpr => {
            for a in node.as_row_expr().unwrap().args.iter() {
                collect_base_var_cols(a, out);
            }
        }
        NodeTag::T_RowCompareExpr => {
            let rc = node.as_row_compare_expr().unwrap();
            for a in rc.largs.iter().chain(rc.rargs.iter()) {
                collect_base_var_cols(a, out);
            }
        }
        NodeTag::T_CaseExpr => {
            let c = node.as_case_expr().unwrap();
            if let Some(a) = c.arg {
                collect_base_var_cols(a, out);
            }
            for w in c.args.iter() {
                let cw = w.as_case_when().expect("CaseWhen");
                collect_base_var_cols(cw.expr.expect("CaseWhen.expr"), out);
                collect_base_var_cols(cw.result.expect("CaseWhen.result"), out);
            }
            if let Some(d) = c.defresult {
                collect_base_var_cols(d, out);
            }
        }
        NodeTag::T_CoalesceExpr => {
            for a in node.as_coalesce_expr().unwrap().args.iter() {
                collect_base_var_cols(a, out);
            }
        }
        NodeTag::T_MinMaxExpr => {
            for a in node.as_min_max_expr().unwrap().args.iter() {
                collect_base_var_cols(a, out);
            }
        }
        NodeTag::T_JsonValueExpr => {
            let j = node.as_json_value_expr().unwrap();
            for e in [j.raw_expr, j.formatted_expr].into_iter().flatten() {
                collect_base_var_cols(e, out);
            }
        }
        NodeTag::T_JsonConstructorExpr => {
            let c = node.as_json_constructor_expr().unwrap();
            for a in c.args.iter() {
                collect_base_var_cols(a, out);
            }
            for e in [c.func, c.coercion].into_iter().flatten() {
                collect_base_var_cols(e, out);
            }
        }
        NodeTag::T_JsonIsPredicate => {
            if let Some(e) = node.as_json_is_predicate().unwrap().expr {
                collect_base_var_cols(e, out);
            }
        }
        // C expression_tree_walker: SubPlan walks testexpr + args (args carry
        // the per-row correlated exprs, e.g. an outer-level agg's Aggref).
        NodeTag::T_SubPlan => {
            let sp = node.as_sub_plan().unwrap();
            if let Some(te) = sp.testexpr {
                collect_base_var_cols(te, out);
            }
            for a in sp.args.iter() {
                collect_base_var_cols(a, out);
            }
        }
        NodeTag::T_AlternativeSubPlan => {
            for sp in node.as_alternative_sub_plan().unwrap().subplans.iter() {
                collect_base_var_cols(sp, out);
            }
        }
        // C's find_cols_walker tail, verbatim: return expression_tree_walker(node,
        // find_cols_walker, context).
        _ => {
            struct Shim<'a, 'v> {
                out: &'a mut PgVec<'v, bool>,
            }
            impl<'mcx, 'a, 'v> ::nodes_core::NodeWalker<'mcx> for Shim<'a, 'v> {
                fn visit(&mut self, node: Node<'mcx>) -> PgResult<bool> {
                    collect_base_var_cols(node, self.out);
                    Ok(false)
                }
            }
            let mut shim = Shim { out };
            // `expression_tree_walker` is infallible for an infallible
            // callback: it only ever propagates an error raised by `visit`,
            // and this `visit` returns `Ok` unconditionally.
            ::nodes_core::expression_tree_walker(node, &mut shim)
                .expect("collect_base_var_cols shim is infallible");
        }
    }
}

// find_hash_columns + build_hash_tables (nodeAgg.c), single grouping set.
pub(super) fn work_mem_block_size(work_mem_kb: i32) -> usize {
    let bytes = (work_mem_kb.max(0) as usize).saturating_mul(1024) / 16;
    let bounded = bytes.clamp(8 * 1024, 8 * 1024 * 1024);
    1usize << (usize::BITS - 1 - bounded.leading_zeros())
}

pub(super) fn init_perhash<'mcx>(
    node: &'mcx Agg<'mcx>,
    estate: &mut EStateData<'mcx>,
    numtrans: usize,
    explain_only: bool,
) -> PgResult<PerHashData<'mcx>> {
    let mcx = estate.es_query_cxt;
    let outer_plan = node
        .plan
        .lefttree
        .and_then(Node::as_plan)
        .unwrap_or_else(|| panic!("ExecInitAgg (nodeAgg.c): Agg without an outer plan"));
    let outer_tlist = &outer_plan.targetlist;
    let outer_natts = outer_tlist.len();
    let num_cols = node.numCols as usize;
    assert!(
        node.grpColIdx.len() == num_cols,
        "init_perhash: numCols {} grpColIdx.len {} strategy {} gsets {}",
        num_cols,
        node.grpColIdx.len(),
        node.aggstrategy,
        node.groupingSets.len()
    );
    assert!(
        node.numGroups > 0,
        "Agg.numGroups unset (planner must estimate it)"
    );

    let mut base_cols: PgVec<'mcx, bool> = vec_with_capacity_in(mcx, outer_natts)?;
    base_cols.resize(outer_natts, false);
    for tle in node.plan.targetlist.iter() {
        collect_base_var_cols(tle, &mut base_cols);
    }
    for q in node.plan.qual.iter() {
        collect_base_var_cols(q, &mut base_cols);
    }

    // find_cols' colnos_needed: unaggregated + aggregated input columns.
    let mut colnos_needed: PgVec<'mcx, bool> = vec_with_capacity_in(mcx, outer_natts)?;
    colnos_needed.resize(outer_natts, false);
    colnos_needed.copy_from_slice(&base_cols);
    for &attno in node.grpColIdx {
        colnos_needed[(attno - 1) as usize] = true;
    }
    {
        let mut aggrefs: PgVec<'mcx, (Node<'mcx>, &'mcx Aggref<'mcx>)> = PgVec::new_in(mcx);
        for tle in node.plan.targetlist.iter() {
            collect_aggrefs(tle, &mut aggrefs)?;
        }
        for q in node.plan.qual.iter() {
            collect_aggrefs(q, &mut aggrefs)?;
        }
        for &(_, aggref) in aggrefs.iter() {
            for a in aggref.args.iter() {
                collect_base_var_cols(a, &mut colnos_needed);
            }
            for a in aggref.aggdirectargs.iter() {
                collect_base_var_cols(a, &mut colnos_needed);
            }
            if let Some(f) = aggref.aggfilter {
                collect_base_var_cols(f, &mut colnos_needed);
            }
        }
    }
    let mut max_colno_needed = 0i32;
    let mut all_cols_needed = true;
    for (i, &n) in colnos_needed.iter().enumerate() {
        if n {
            max_colno_needed = (i + 1) as i32;
        } else {
            all_cols_needed = false;
        }
    }

    let mut hash_grp_col_idx_input: PgVec<'mcx, i16> = vec_with_capacity_in(mcx, outer_natts)?;
    for &attno in node.grpColIdx {
        hash_grp_col_idx_input.push(attno);
        base_cols[(attno - 1) as usize] = false;
    }
    for (i, &needed) in base_cols.iter().enumerate() {
        if needed {
            hash_grp_col_idx_input.push((i + 1) as i16);
        }
    }
    let largest_grp_col_idx = hash_grp_col_idx_input
        .iter()
        .map(|&a| a as i32)
        .max()
        .unwrap_or(0);

    let mut hash_tlist = types_nodes::list::NodeList::nil();
    for &attno in hash_grp_col_idx_input.iter() {
        hash_tlist.lappend(mcx, outer_tlist.nth((attno - 1) as usize))?;
    }
    let hash_desc = execscan::exec_type_from_tl(mcx, &hash_tlist)?;
    let outer_desc = execscan::exec_type_from_tl(mcx, outer_tlist)?;

    let (eqfuncoids, hashfunctions) =
        ::execgrouping::exec_tuples_hash_prepare(mcx, node.grpOperators)?;

    let additionalsize = numtrans * core::mem::size_of::<AggPerGroup>();
    let hashentrysize = hash_agg_entry_size(
        numtrans,
        outer_plan.plan_width.max(0) as usize,
        node.transitionSpace as usize,
    );
    let (mem_limit, hash_ngroups_limit, planned_partitions) =
        hash_agg_set_limits(hashentrysize, node.numGroups as f64, 0);
    estate.es_agg_instrumentation.push((
        node.plan.plan_node_id,
        ::types_core::instrument::AggregateInstrumentation {
            hash_batches_used: 1,
            hash_planned_partitions: planned_partitions as i32,
            ..Default::default()
        },
    ));
    // ExecInitAgg (nodeAgg.c:3721): EXPLAIN never fills the table, so skip
    // its (numGroups-sized) allocation.
    let nbuckets = if explain_only {
        1
    } else {
        hash_choose_num_buckets(hashentrysize, node.numGroups, mem_limit)
    };

    let mut key_col_idx: PgVec<'mcx, i16> = vec_with_capacity_in(mcx, num_cols)?;
    for i in 0..num_cols {
        key_col_idx.push((i + 1) as i16);
    }

    let hashtable = ::execgrouping::build_tuple_hash_table(
        mcx,
        &hash_desc,
        &key_col_idx,
        &eqfuncoids,
        &hashfunctions,
        node.grpCollations,
        nbuckets,
        additionalsize,
        // C build_hash_table.
        node.aggsplit & AGGSPLITOP_SKIPFINAL != 0,
    )?;
    let hashslot =
        exectuples::make_tuple_table_slot(mcx, TupleSlotKind::Virtual, Some(hash_desc.clone()));
    let retrieve_slot =
        exectuples::make_tuple_table_slot(mcx, TupleSlotKind::MinimalTuple, Some(hash_desc));
    let first_slot =
        exectuples::make_tuple_table_slot(mcx, TupleSlotKind::Virtual, Some(outer_desc.clone()));
    let rslot = exectuples::make_tuple_table_slot(
        mcx,
        TupleSlotKind::MinimalTuple,
        Some(outer_desc.clone()),
    );
    let wslot = exectuples::make_tuple_table_slot(mcx, TupleSlotKind::Virtual, Some(outer_desc));
    let table_ctx = mcx.context().new_child_bump_with_max_block_size(
        "HashAgg table context",
        work_mem_block_size(init_small::globals::work_mem()),
    );
    let tmp_ctx = mcx.context().new_child_bump("HashAgg spill tuple");

    let cell_layout = Layout::new::<NonNull<AggPerGroup>>();
    let raw = mcx
        .allocate(cell_layout)
        .map_err(|_| mcx.oom(cell_layout.size()))?;
    let pergroup_cell: NonNull<NonNull<AggPerGroup>> = raw.cast();
    // SAFETY: fresh allocation of the cell's exact layout; repointed before
    // every evaltrans run (lookup_hash_entry).
    unsafe { pergroup_cell.write(NonNull::dangling()) };

    Ok(PerHashData {
        hashtable,
        hashslot,
        retrieve_slot,
        first_slot,
        num_cols,
        hash_grp_col_idx_input,
        largest_grp_col_idx,
        outer_natts,
        pergroup_cell,
        hash_ngroups_limit,
        hash_ngroups_current: 0,
        hash_mem_limit: mem_limit,
        table_filled: false,
        hashiter: 0,
        table_ctx,
        spill: HashSpillState {
            mode: false,
            ever_spilled: false,
            tapeset: None,
            spill: None,
            batches: PgVec::new_in(mcx),
            all_cols_needed,
            max_colno_needed,
            colnos_needed,
            rslot,
            wslot,
            read_buf: PgVec::new_in(mcx),
            tmp_ctx,
            input_card: node.numGroups as f64,
            used_bits: 0,
            hashentrysize,
        },
    })
}

pub(super) const SIZEOF_MINIMAL_TUPLE_HEADER: usize = 15;

// C: sizeof(MemoryChunk) = 8 in production builds (memutils_memorychunk.h).
pub(super) const CHUNKHDRSZ: usize = 8;

pub(super) const fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}

/// C `hash_agg_entry_size` (nodeAgg.c).
pub fn hash_agg_entry_size(num_trans: usize, tuple_width: usize, transition_space: usize) -> f64 {
    let tuple_size = maxalign(SIZEOF_MINIMAL_TUPLE_HEADER) + tuple_width;
    let tuple_chunk_size = maxalign(tuple_size);
    let pergroup_chunk_size = num_trans * core::mem::size_of::<AggPerGroup>();
    let transition_chunk_size = if transition_space > 0 {
        CHUNKHDRSZ + transition_space.next_power_of_two()
    } else {
        0
    };
    (16 + tuple_chunk_size + pergroup_chunk_size + transition_chunk_size) as f64
}

pub(super) const HASHAGG_PARTITION_FACTOR: f64 = 1.50;

pub(super) const HASHAGG_MIN_PARTITIONS: f64 = 4.0;

pub(super) const HASHAGG_MAX_PARTITIONS: f64 = 1024.0;

pub(super) const HASHAGG_READ_BUFFER_SIZE: f64 = 8192.0;

pub(super) const HASHAGG_WRITE_BUFFER_SIZE: f64 = 8192.0;

// C my_log2 (dynahash.c): ceil(log2(num)).
pub(super) fn my_log2(num: i64) -> u32 {
    if num <= 1 {
        return 0;
    }
    64 - ((num - 1) as u64).leading_zeros()
}

/// C `hash_choose_num_partitions` (nodeAgg.c) -> (npartitions,
/// partition_bits).
pub(super) fn hash_choose_num_partitions(
    input_groups: f64,
    hashentrysize: f64,
    used_bits: u32,
) -> (usize, u32) {
    let hash_mem_limit = ::execgrouping::get_hash_memory_limit() as f64;
    let partition_limit =
        (hash_mem_limit * 0.25 - HASHAGG_READ_BUFFER_SIZE) / HASHAGG_WRITE_BUFFER_SIZE;
    let mem_wanted = HASHAGG_PARTITION_FACTOR * input_groups * hashentrysize;
    let mut dpartitions = 1.0 + (mem_wanted / hash_mem_limit);
    if dpartitions > partition_limit {
        dpartitions = partition_limit;
    }
    dpartitions = dpartitions.clamp(HASHAGG_MIN_PARTITIONS, HASHAGG_MAX_PARTITIONS);
    let mut partition_bits = my_log2(dpartitions as i64);
    if partition_bits + used_bits >= 32 {
        partition_bits = 32 - used_bits;
    }
    (1usize << partition_bits, partition_bits)
}

/// C `hash_choose_num_buckets` (nodeAgg.c).
pub(super) fn hash_choose_num_buckets(hashentrysize: f64, ngroups: i64, memory: usize) -> usize {
    let max_nbuckets = ((memory as f64 / hashentrysize) as usize) >> 1;
    (ngroups.max(0) as usize).min(max_nbuckets).max(1)
}

/// C `hash_agg_set_limits` (nodeAgg.c) -> (mem_limit, ngroups_limit,
/// num_partitions).
pub fn hash_agg_set_limits(
    hashentrysize: f64,
    input_groups: f64,
    used_bits: u32,
) -> (usize, u64, usize) {
    let hash_mem_limit = ::execgrouping::get_hash_memory_limit();
    if input_groups * hashentrysize <= hash_mem_limit as f64 {
        return (
            hash_mem_limit,
            (hash_mem_limit as f64 / hashentrysize) as u64,
            0,
        );
    }
    let (npartitions, _) = hash_choose_num_partitions(input_groups, hashentrysize, used_bits);
    let partition_mem =
        (HASHAGG_READ_BUFFER_SIZE + HASHAGG_WRITE_BUFFER_SIZE * npartitions as f64) as usize;
    let mem_limit = if hash_mem_limit > 4 * partition_mem {
        hash_mem_limit - partition_mem
    } else {
        (hash_mem_limit as f64 * 0.75) as usize
    };
    let ngroups_limit = if mem_limit as f64 > hashentrysize {
        (mem_limit as f64 / hashentrysize) as u64
    } else {
        1
    };
    (mem_limit, ngroups_limit, npartitions)
}
