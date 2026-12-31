//! The hash tables of grouping sets at the start (nodeAgg.c, find_hash_columns, build_hash_tables).

use super::*;

// find_hash_columns + build_hash_tables (nodeAgg.c), grouping-sets form.
#[allow(clippy::too_many_arguments)]
pub(crate) fn init_hash_sets<'mcx>(
    node: &'mcx Agg<'mcx>,
    estate: &mut EStateData<'mcx>,
    hashed_nodes: &[&'mcx Agg<'mcx>],
    all_grouped: &[i16],
    scan_desc: &Rc<TupleDescData<'mcx>>,
    numtrans: usize,
    specs: &[AggTransSpec<'_, 'mcx>],
    fm_agg_node: FmNodePtr,
    params: ParamBind<'mcx>,
    explain_only: bool,
) -> PgResult<HashSetsState<'mcx>> {
    let mcx = estate.es_query_cxt;
    let outer_plan = node
        .plan
        .lefttree
        .and_then(Node::as_plan)
        .unwrap_or_else(|| panic!("ExecInitAgg (nodeAgg.c): Agg without an outer plan"));
    let outer_tlist = &outer_plan.targetlist;
    let outer_natts = outer_tlist.len();
    let num_hashes = hashed_nodes.len();

    let mut base_cols: PgVec<'mcx, bool> = vec_with_capacity_in(mcx, outer_natts)?;
    base_cols.resize(outer_natts, false);
    for tle in node.plan.targetlist.iter() {
        crate::collect_base_var_cols(tle, &mut base_cols);
    }
    for q in node.plan.qual.iter() {
        crate::collect_base_var_cols(q, &mut base_cols);
    }

    let hashentrysize = crate::hash_agg_entry_size(
        numtrans,
        outer_plan.plan_width.max(0) as usize,
        node.transitionSpace as usize,
    );
    let total_groups: f64 = hashed_nodes.iter().map(|a| a.numGroups as f64).sum();
    let (mem_limit, hash_ngroups_limit, planned_partitions) =
        crate::hash_agg_set_limits(hashentrysize, total_groups, 0);
    estate.es_agg_instrumentation.push((
        node.plan.plan_node_id,
        ::types_core::instrument::AggregateInstrumentation {
            hash_batches_used: 1,
            hash_planned_partitions: planned_partitions as i32,
            ..Default::default()
        },
    ));

    let mut perhash: PgVec<'mcx, PerHashSetData<'mcx>> = droppy_vec(mcx, num_hashes)?;
    for &aggnode in hashed_nodes {
        let num_cols = aggnode.numCols as usize;
        assert!(num_cols > 0 && aggnode.grpColIdx.len() == num_cols);
        assert!(
            aggnode.numGroups > 0,
            "Agg.numGroups unset (planner must estimate it)"
        );

        let mut grouped_cols: PgVec<'mcx, i16> = vec_with_capacity_in(mcx, num_cols)?;
        grouped_cols.extend_from_slice(&aggnode.grpColIdx[..num_cols]);
        grouped_cols.sort_unstable();

        // Vars nulled by prepare_projection_slot for this set (grouped
        // elsewhere only) are not worth storing (C find_hash_columns).
        let mut colnos: PgVec<'mcx, bool> = vec_with_capacity_in(mcx, outer_natts)?;
        colnos.extend_from_slice(&base_cols);
        for &attnum in all_grouped {
            if !grouped_cols.contains(&attnum) {
                colnos[(attnum - 1) as usize] = false;
            }
        }
        let mut hash_grp_col_idx_input: PgVec<'mcx, i16> =
            vec_with_capacity_in(mcx, outer_natts + num_cols)?;
        for &attno in &aggnode.grpColIdx[..num_cols] {
            hash_grp_col_idx_input.push(attno);
            colnos[(attno - 1) as usize] = false;
        }
        for (i, &needed) in colnos.iter().enumerate() {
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

        let (eqfuncoids, hashfunctions) =
            ::execgrouping::exec_tuples_hash_prepare(mcx, aggnode.grpOperators)?;
        // ExecInitAgg (nodeAgg.c:3721): EXPLAIN never fills the table, so
        // skip its (numGroups-sized) allocation.
        let nbuckets = if explain_only {
            1
        } else {
            crate::hash_choose_num_buckets(hashentrysize, aggnode.numGroups, mem_limit / num_hashes)
        };
        let mut key_col_idx: PgVec<'mcx, i16> = vec_with_capacity_in(mcx, num_cols)?;
        for i in 0..num_cols {
            key_col_idx.push((i + 1) as i16);
        }
        let additionalsize = numtrans * core::mem::size_of::<AggPerGroup>();
        let hashtable = ::execgrouping::build_tuple_hash_table(
            mcx,
            &hash_desc,
            &key_col_idx,
            &eqfuncoids,
            &hashfunctions,
            aggnode.grpCollations,
            nbuckets,
            additionalsize,
            false,
        )?;
        let hashslot =
            exectuples::make_tuple_table_slot(mcx, TupleSlotKind::Virtual, Some(hash_desc.clone()));
        let retrieve_slot =
            exectuples::make_tuple_table_slot(mcx, TupleSlotKind::MinimalTuple, Some(hash_desc));

        let cell_layout = Layout::new::<NonNull<AggPerGroup>>();
        let raw = mcx
            .allocate(cell_layout)
            .map_err(|_| mcx.oom(cell_layout.size()))?;
        let cell: NonNull<NonNull<AggPerGroup>> = raw.cast();
        // SAFETY: fresh allocation; repointed before every trans-program run
        // (lookup_hash_entries).
        unsafe { cell.write(NonNull::dangling()) };

        // A refill batch (agg_refill_hash_table_gs) advances exactly one set's cell per row.
        let refill_trans = ::executils::with_subplan_compile_env(estate, |env| {
            exec_build_agg_trans_hashed_subplans(mcx, specs, cell, fm_agg_node, params, env)
        })?;

        perhash.push(PerHashSetData {
            hashtable,
            hashslot,
            retrieve_slot,
            hash_grp_col_idx_input,
            largest_grp_col_idx,
            grouped_cols,
            cell,
            hashiter: 0,
            num_groups: aggnode.numGroups as f64,
            spill: None,
            refill_trans,
        });
    }

    // C colnos_needed/all_cols_needed/max_colno_needed (find_cols): the spilled tuple shape must
    // carry every grouping column of every set (all_grouped is the union across the whole node,
    // sorted+hashed) AND every aggregated input column.
    let mut colnos_needed = base_cols;
    for &attnum in all_grouped {
        colnos_needed[(attnum - 1) as usize] = true;
    }
    {
        let mut aggrefs: PgVec<'mcx, (Node<'mcx>, &'mcx types_nodes::primnodes::Aggref<'mcx>)> =
            PgVec::new_in(mcx);
        for tle in node.plan.targetlist.iter() {
            crate::collect_aggrefs(tle, &mut aggrefs)?;
        }
        for q in node.plan.qual.iter() {
            crate::collect_aggrefs(q, &mut aggrefs)?;
        }
        for &(_, aggref) in aggrefs.iter() {
            for a in aggref.args.iter() {
                crate::collect_base_var_cols(a, &mut colnos_needed);
            }
            for a in aggref.aggdirectargs.iter() {
                crate::collect_base_var_cols(a, &mut colnos_needed);
            }
            if let Some(f) = aggref.aggfilter {
                crate::collect_base_var_cols(f, &mut colnos_needed);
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
    let outer_desc = execscan::exec_type_from_tl(mcx, outer_tlist)?;
    let rslot = exectuples::make_tuple_table_slot(
        mcx,
        TupleSlotKind::MinimalTuple,
        Some(outer_desc.clone()),
    );
    let wslot = exectuples::make_tuple_table_slot(mcx, TupleSlotKind::Virtual, Some(outer_desc));
    let tmp_ctx = mcx.context().new_child_bump("HashAgg spill tuple");

    let hash_first_slot =
        exectuples::make_tuple_table_slot(mcx, TupleSlotKind::Virtual, Some(scan_desc.clone()));
    Ok(HashSetsState {
        perhash,
        hash_first_slot,
        hash_ngroups_limit,
        hash_ngroups_current: 0,
        hash_mem_limit: mem_limit,
        hashentrysize,
        spill_mode: false,
        ever_spilled: false,
        tapeset: None,
        hash_batches: PgVec::new_in(mcx),
        all_cols_needed,
        max_colno_needed,
        colnos_needed,
        rslot,
        wslot,
        read_buf: PgVec::new_in(mcx),
        tmp_ctx,
        table_filled: false,
        current_set: 0,
        hash_trans: None,
    })
}
