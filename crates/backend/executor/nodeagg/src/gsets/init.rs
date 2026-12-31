//! ExecInitAgg's part for grouping sets: their phases and hash tables (nodeAgg.c).

use super::*;

pub(crate) fn phase_aggnode<'mcx>(node: &'mcx Agg<'mcx>, phaseidx: usize) -> &'mcx Agg<'mcx> {
    if phaseidx == 0 {
        node
    } else {
        node.chain
            .nth(phaseidx - 1)
            .as_agg()
            .unwrap_or_else(|| panic!("ExecInitAgg (nodeAgg.c): Agg.chain cell is not an Agg"))
    }
}

/// The most sets one sorted phase groups by at once: each has an aggcontext of its own (C aggcontexts[maxsets]).
pub(crate) fn max_sorted_sets<'mcx>(node: &'mcx Agg<'mcx>) -> usize {
    (0..=node.chain.len())
        .map(|i| phase_aggnode(node, i))
        .filter(|a| matches!(a.aggstrategy, AGG_SORTED | AGG_PLAIN))
        .map(|a| a.groupingSets.len().max(1))
        .max()
        .unwrap_or(0)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn init_grouping_sets<'mcx>(
    node: &'mcx Agg<'mcx>,
    estate: &mut EStateData<'mcx>,
    outer_desc_static: Option<Rc<TupleDescData<'static>>>,
    specs: &[AggTransSpec<'_, 'mcx>],
    numtrans: usize,
    fm_agg_node: FmNodePtr,
    params: ParamBind<'mcx>,
    tmpcontext: ::executils::EcxtId,
    explain_only: bool,
) -> PgResult<PgBox<'mcx, GroupingSetsState<'mcx>>> {
    let mcx = estate.es_query_cxt;
    let numnodes = 1 + node.chain.len();

    // C's phase split: AGG_HASHED/AGG_MIXED aggnodes are phase-0 hash sets,
    // the rest are sorted phases in chain order.
    let mut sorted_nodes: PgVec<'mcx, &'mcx Agg<'mcx>> = vec_with_capacity_in(mcx, numnodes)?;
    let mut hashed_nodes: PgVec<'mcx, &'mcx Agg<'mcx>> = vec_with_capacity_in(mcx, numnodes)?;
    let mut maxsets = 1usize;
    for phaseidx in 0..numnodes {
        let aggnode = phase_aggnode(node, phaseidx);
        match aggnode.aggstrategy {
            AGG_HASHED | AGG_MIXED => hashed_nodes.push(aggnode),
            AGG_SORTED | AGG_PLAIN => sorted_nodes.push(aggnode),
            s => types_error::elog_error!(
                "ExecInitAgg (nodeAgg.c): grouping-sets strategy {s} cannot happen"
            ),
        }
        maxsets = maxsets.max(aggnode.groupingSets.len());
    }
    let mixed = node.aggstrategy == AGG_MIXED;
    debug_assert!(hashed_nodes.is_empty() || node.aggstrategy == AGG_HASHED || mixed);
    let numphases = sorted_nodes.len();

    let mut pergroups: PgVec<'mcx, PgVec<'mcx, AggPerGroup>> = droppy_vec(mcx, maxsets)?;
    let mut pergroup_bases: PgVec<'mcx, NonNull<AggPerGroup>> = vec_with_capacity_in(mcx, maxsets)?;
    for _ in 0..maxsets {
        let mut pg: PgVec<'mcx, AggPerGroup> = vec_with_capacity_in(mcx, numtrans.max(1))?;
        ::mcx::pgvec_resize(
            &mut pg,
            numtrans,
            AggPerGroup {
                trans_value: ::datum::Datum::null(),
                trans_value_is_null: true,
                no_trans_value: true,
            },
        )?;
        pergroup_bases.push(NonNull::new(pg.as_mut_ptr()).unwrap());
        pergroups.push(pg);
    }

    let outer_plan = node
        .plan
        .lefttree
        .and_then(Node::as_plan)
        .unwrap_or_else(|| panic!("ExecInitAgg (nodeAgg.c): Agg without an outer plan"));
    let scan_desc = execscan::exec_type_from_tl(mcx, &outer_plan.targetlist)?;

    // The gset column lists are grpColIdx prefixes, so each node's grouped
    // union is grpColIdx[..numCols].
    let mut all_grouped: PgVec<'mcx, i16> = PgVec::new_in(mcx);
    for phaseidx in 0..numnodes {
        let aggnode = phase_aggnode(node, phaseidx);
        for &c in &aggnode.grpColIdx[..aggnode.numCols as usize] {
            if !all_grouped.contains(&c) {
                all_grouped.push(c);
            }
        }
    }

    let mut hash = if hashed_nodes.is_empty() {
        None
    } else {
        Some(init_hash_sets(
            node,
            estate,
            &hashed_nodes,
            &all_grouped,
            &scan_desc,
            numtrans,
            specs,
            fm_agg_node,
            params,
            explain_only,
        )?)
    };
    let hash_cells: Vec<NonNull<NonNull<AggPerGroup>>> = hash
        .as_ref()
        .map(|h| h.perhash.iter().map(|ph| ph.cell).collect())
        .unwrap_or_default();
    if let Some(h) = hash.as_mut() {
        if sorted_nodes.is_empty() {
            h.hash_trans = Some(::executils::with_subplan_compile_env(estate, |env| {
                exec_build_agg_trans_mixed_subplans(
                    mcx,
                    specs,
                    &[],
                    &hash_cells,
                    fm_agg_node,
                    params,
                    env,
                )
            })?);
        }
    }
    let per_tuple = estate.ecxt(tmpcontext).per_tuple_mcx();
    if let Some(h) = hash.as_mut() {
        if let Some(et) = h.hash_trans.as_mut() {
            // SAFETY: the tmpcontext ExprContext outlives every phase program.
            unsafe { et.arm_result_mcx_raw(per_tuple) };
        }
        for ph in h.perhash.iter_mut() {
            // SAFETY: the tmpcontext ExprContext outlives every phase program.
            unsafe { ph.refill_trans.arm_result_mcx_raw(per_tuple) };
            // C BuildTupleHashTable tempcxt (lib.rs init note): probe-time
            // detoasts of compressed by-ref keys must live in the per-row
            // reset context, not query memory — bounded, spill-accountable.
            // SAFETY: same outlives argument as the arming above.
            unsafe { ph.hashtable.set_temp_ctx_raw(per_tuple) };
        }
    }
    let mut phases: PgVec<'mcx, PerPhaseData<'mcx>> = droppy_vec(mcx, numphases)?;
    for (phaseidx, &aggnode) in sorted_nodes.iter().enumerate() {
        let sortnode = if core::ptr::eq(aggnode, node) {
            None
        } else {
            aggnode.plan.lefttree.and_then(Node::as_sort)
        };
        let num_cols = aggnode.numCols as usize;
        let numsets = aggnode.groupingSets.len();
        let mut gset_lengths: PgVec<'mcx, usize> = vec_with_capacity_in(mcx, numsets)?;
        let mut grouped_cols: PgVec<'mcx, PgVec<'mcx, i16>> = droppy_vec(mcx, numsets)?;
        for set in aggnode.groupingSets.iter() {
            let len = set
                .as_int_list()
                .unwrap_or_else(|| {
                    panic!("ExecInitAgg (nodeAgg.c): Agg.groupingSets cell is not an int list")
                })
                .len();
            // C: each set's columns are a grpColIdx prefix (planner contract).
            let mut cols: PgVec<'mcx, i16> = vec_with_capacity_in(mcx, len)?;
            cols.extend_from_slice(&aggnode.grpColIdx[..len]);
            cols.sort_unstable();
            for &c in cols.iter() {
                if !all_grouped.contains(&c) {
                    all_grouped.push(c);
                }
            }
            gset_lengths.push(len);
            grouped_cols.push(cols);
        }

        let mut eqfunctions: PgVec<'mcx, Option<PgBox<'mcx, ExprState<'mcx>>>> =
            droppy_vec(mcx, num_cols)?;
        for _ in 0..num_cols {
            eqfunctions.push(None);
        }
        if aggnode.aggstrategy == AGG_SORTED {
            debug_assert!(num_cols > 0);
            for k in 0..numsets {
                let length = gset_lengths[k];
                if length == 0 || eqfunctions[length - 1].is_some() {
                    continue;
                }
                eqfunctions[length - 1] = Some(build_grouping_equal_prefix(
                    mcx, &scan_desc, aggnode, length,
                )?);
            }
            if eqfunctions[num_cols - 1].is_none() {
                eqfunctions[num_cols - 1] = Some(build_grouping_equal_prefix(
                    mcx, &scan_desc, aggnode, num_cols,
                )?);
            }
            let per_tuple_eq = estate.ecxt(tmpcontext).per_tuple_mcx();
            for eq in eqfunctions.iter_mut().flatten() {
                // Boundary eqs detoast compressed by-ref keys through the
                // frame's result mcx; C runs them in tmpcontext per-tuple
                // memory, reset per input row.
                // SAFETY: the tmpcontext ExprContext outlives every phase
                // program (same estate).
                unsafe { eq.arm_result_mcx_raw(per_tuple_eq) };
            }
        }

        let nsets_eff = numsets.max(1);
        let mut evaltrans = ::executils::with_subplan_compile_env(estate, |env| {
            if phaseidx == 0 && !hash_cells.is_empty() {
                exec_build_agg_trans_mixed_subplans(
                    mcx,
                    specs,
                    &pergroup_bases[..nsets_eff],
                    &hash_cells,
                    fm_agg_node,
                    params,
                    env,
                )
            } else {
                exec_build_agg_trans_gsets_subplans(
                    mcx,
                    specs,
                    &pergroup_bases[..nsets_eff],
                    fm_agg_node,
                    params,
                    env,
                )
            }
        })?;
        // By-ref transfn results ride the armed per-tuple mcx (lib.rs note).
        // SAFETY: the tmpcontext ExprContext outlives every phase program.
        unsafe { evaltrans.arm_result_mcx_raw(estate.ecxt(tmpcontext).per_tuple_mcx()) };

        phases.push(PerPhaseData {
            aggstrategy: aggnode.aggstrategy,
            num_cols,
            numsets,
            gset_lengths,
            grouped_cols,
            eqfunctions,
            evaltrans,
            sortnode,
        });
    }
    all_grouped.sort_unstable_by(|a, b| b.cmp(a));

    let cell_layout = core::alloc::Layout::new::<GroupedColsCell>();
    let raw = mcx
        .allocate(cell_layout)
        .map_err(|_| mcx.oom(cell_layout.size()))?;
    let grouped_cols_cell: NonNull<GroupedColsCell> = raw.cast();
    // SAFETY: fresh allocation.
    unsafe {
        grouped_cols_cell.write(GroupedColsCell {
            ptr: core::ptr::null(),
            len: 0,
        })
    };

    let first_slot = exectuples::make_tuple_table_slot(
        mcx,
        TupleSlotKind::MinimalTuple,
        Some(scan_desc.clone()),
    );
    let pending_slot = exectuples::make_tuple_table_slot(
        mcx,
        TupleSlotKind::MinimalTuple,
        Some(scan_desc.clone()),
    );
    let sort_slot =
        exectuples::make_tuple_table_slot(mcx, TupleSlotKind::MinimalTuple, Some(scan_desc));
    let slot_mcx = crate::make_owned_context(
        mcx,
        mcx.context().new_child("Agg Grouping Sets Group Slots"),
    )?;
    let sort_desc = if numphases > 1 {
        Some(outer_desc_static.unwrap_or_else(|| {
            panic!("ExecInitAgg (nodeAgg.c): chained grouping sets need the outer result type")
        }))
    } else {
        None
    };

    let hash = hash;
    let pure_hashed = numphases == 0;

    let mut gs = ::mcx::alloc_in(
        mcx,
        GroupingSetsState {
            phases,
            current_phase: 0,
            projected_set: -1,
            input_done: false,
            all_grouped_cols_desc: all_grouped,
            _pergroups: pergroups,
            pergroup_bases,
            first_slot,
            first_stored: false,
            pending_slot,
            slot_mcx,
            have_pending: false,
            sort_in: None,
            sort_out: None,
            sort_slot,
            sort_desc,
            grouped_cols_cell,
            hash,
            mixed,
            in_hash_mode: pure_hashed,
        },
    )?;
    if !pure_hashed {
        initialize_phase(&mut gs, 0)?;
    }
    Ok(gs)
}

pub(crate) fn build_grouping_equal_prefix<'mcx>(
    mcx: Mcx<'mcx>,
    desc: &Rc<TupleDescData<'mcx>>,
    aggnode: &Agg<'_>,
    length: usize,
) -> PgResult<PgBox<'mcx, ExprState<'mcx>>> {
    let mut eqfuncoids: PgVec<'mcx, Oid> = vec_with_capacity_in(mcx, length)?;
    for &op in &aggnode.grpOperators[..length] {
        eqfuncoids.push(lsyscache::get_opcode(op)?);
    }
    ::execexpr::exec_build_grouping_equal(
        mcx,
        desc,
        desc,
        &aggnode.grpColIdx[..length],
        &eqfuncoids,
        &aggnode.grpCollations[..length],
    )
}
