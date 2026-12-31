//! The state of one aggregate's transitions, its sorts among it (nodeAgg.c, build_pertrans_for_aggref).

use super::*;

pub(super) fn alloc_wide_fcinfo<'mcx>(
    mcx: ::mcx::Mcx<'mcx>,
    collation: Oid,
) -> PgResult<NonNull<LocalFcinfo<FUNC_MAX_ARGS>>> {
    let layout = Layout::new::<LocalFcinfo<FUNC_MAX_ARGS>>();
    let raw = mcx.allocate(layout).map_err(|_| mcx.oom(layout.size()))?;
    let p: NonNull<LocalFcinfo<FUNC_MAX_ARGS>> = raw.cast();
    // SAFETY: fresh allocation of the exact layout; the frame has no drop glue.
    unsafe { p.write(LocalFcinfo::<FUNC_MAX_ARGS>::new(collation)) };
    Ok(p)
}

pub(super) struct PerTransSortData<'mcx> {
    pub(super) transno: usize,
    pub(super) num_inputs: usize,
    /// One input under one sort key: its values are sorted as they are, any other's as tuples.
    pub(super) datum_sort: bool,
    pub(super) num_trans_inputs: usize,
    pub(super) num_distinct_cols: usize,
    // C aggpresorted DISTINCT (ExecEvalPreOrderedDistinctSingle/Multi): no sortstate.
    pub(super) presorted: bool,
    pub(super) haslast: bool,
    // Single-column comparand.
    pub(super) last_single: NullableDatum,
    pub(super) last_buf: PgVec<'mcx, u8>,
    pub(super) input_byval: bool,
    pub(super) input_typlen: i16,
    pub(super) sortdesc: Rc<TupleDescData<'mcx>>,
    pub(super) sort_col_idx: PgVec<'mcx, i16>,
    pub(super) sort_ops: PgVec<'mcx, Oid>,
    pub(super) sort_collations: PgVec<'mcx, Oid>,
    pub(super) sort_nulls_first: PgVec<'mcx, bool>,
    pub(super) equalfn_one: Option<FmgrInfo>,
    pub(super) equalfn_multi: Option<PgBox<'mcx, ExprState<'mcx>>>,
    pub(super) transfn: FmgrInfo,
    pub(super) agg_collation: Oid,
    pub(super) wide_fcinfo: Option<NonNull<LocalFcinfo<FUNC_MAX_ARGS>>>,
    pub(super) scratch: NonNull<NullableDatum>,
    pub(super) flag: NonNull<bool>,
    // One sortstate per grouping set (C sortstates[maxsets]); [0] otherwise.
    pub(super) sortstates: Vec<Option<Tuplesort>>,
    pub(super) insert_slot: Option<SlotData<'mcx>>,
    pub(super) slot1: Option<SlotData<'mcx>>,
    pub(super) slot2: Option<SlotData<'mcx>>,
}

impl PerTransSortData<'_> {
    /// C's persistent `transfn_fcinfo`, armed for one replay batch: the caller's stack frame when
    /// the arity fits, else the entry's arena frame (`wide_fcinfo`) with its header re-armed.
    #[inline]
    pub(super) fn arm_transfn_fcinfo<'a>(
        &self,
        small: &'a mut LocalFcinfo<MAX_ORDERED_TRANS_ARGS>,
    ) -> &'a mut FunctionCallInfoBaseData {
        let fcinfo: &'a mut FunctionCallInfoBaseData = match self.wide_fcinfo {
            // SAFETY: query-lifetime arena frame owned by this entry.
            Some(p) => {
                let wide = unsafe { &mut *p.as_ptr() };
                wide.rearm(self.agg_collation);
                wide
            }
            None => small,
        };
        fcinfo.nargs = (self.num_trans_inputs + 1) as i16;
        fcinfo
    }
}

pub(super) fn init_pertrans_sort<'mcx>(
    mcx: ::mcx::Mcx<'mcx>,
    aggref: &'mcx Aggref<'mcx>,
    transno: usize,
    transfn_oid: Oid,
    agg_collation: Oid,
    presorted: bool,
) -> PgResult<(PerTransSortData<'mcx>, AggOrderedSpec)> {
    let num_inputs = aggref.args.len();
    let num_trans_inputs = aggref.aggargtypes.len();
    let wide_fcinfo = if num_trans_inputs + 1 > MAX_ORDERED_TRANS_ARGS {
        Some(alloc_wide_fcinfo(mcx, agg_collation)?)
    } else {
        None
    };
    // By construction aggorder is a prefix of aggdistinct (transformDistinctClause).
    let sortlist = if !aggref.aggdistinct.is_nil() {
        &aggref.aggdistinct
    } else {
        &aggref.aggorder
    };
    let num_sort_cols = sortlist.len();
    let num_distinct_cols = aggref.aggdistinct.len();
    debug_assert!(num_sort_cols > 0);
    debug_assert!(num_sort_cols >= aggref.aggorder.len());
    let sortdesc = execscan::exec_type_from_tl(mcx, &aggref.args)?;

    let mut sort_col_idx: PgVec<'mcx, i16> = vec_with_capacity_in(mcx, num_sort_cols)?;
    let mut sort_ops: PgVec<'mcx, Oid> = vec_with_capacity_in(mcx, num_sort_cols)?;
    let mut sort_collations: PgVec<'mcx, Oid> = vec_with_capacity_in(mcx, num_sort_cols)?;
    let mut sort_nulls_first: PgVec<'mcx, bool> = vec_with_capacity_in(mcx, num_sort_cols)?;
    for sc_node in sortlist {
        let scl = sc_node.as_sort_group_clause().expect("agg sortlist cell");
        let tle = aggref
            .args
            .iter()
            .find_map(|n| {
                let t = n.as_target_entry().expect("Aggref.args cell");
                (t.ressortgroupref == scl.tleSortGroupRef).then_some(t)
            })
            .expect("agg ORDER BY/DISTINCT expression not found in Aggref.args");
        assert!(
            scl.sortop != 0,
            "sortless SortGroupClause survived the parser"
        );
        sort_col_idx.push(tle.resno);
        sort_ops.push(scl.sortop);
        sort_collations.push(execscan::expr_collation(tle.expr));
        sort_nulls_first.push(scl.nulls_first);
    }

    let mut equalfn_one = None;
    let mut equalfn_multi = None;
    if num_distinct_cols > 0 {
        let mut eqfuncoids: PgVec<'mcx, Oid> = vec_with_capacity_in(mcx, num_distinct_cols)?;
        for sc_node in &aggref.aggdistinct {
            let scl = sc_node.as_sort_group_clause().expect("aggdistinct cell");
            eqfuncoids.push(lsyscache::get_opcode(scl.eqop)?);
        }
        if num_distinct_cols == 1 {
            equalfn_one = Some(fmgr_core::fmgr_info(eqfuncoids[0])?);
        } else {
            equalfn_multi = Some(::execexpr::exec_build_grouping_equal(
                mcx,
                &sortdesc,
                &sortdesc,
                &sort_col_idx[..num_distinct_cols],
                &eqfuncoids,
                &sort_collations[..num_distinct_cols],
            )?);
        }
    }

    let mut transfn = fmgr_core::fmgr_info(transfn_oid)?;
    let mut fnexpr_types: PgVec<'mcx, Oid> = vec_with_capacity_in(mcx, num_trans_inputs + 1)?;
    fnexpr_types.push(aggref.aggtranstype);
    for t in aggref.aggargtypes.iter() {
        fnexpr_types.push(t);
    }
    // SAFETY: leaked into the query arena.
    let fnexpr_types: &'static [Oid] = unsafe { core::mem::transmute(fnexpr_types.leak()) };
    let carrier = ::mcx::alloc_leak_in(
        mcx,
        ::types_core::fmgr::AggFnArgTypes {
            rettype: aggref.aggtranstype,
            argtypes: fnexpr_types,
            variadic: aggref.aggvariadic,
            stable: 0,
            inputcollid: aggref.inputcollid,
        },
    )?;
    // SAFETY: carrier is arena-backed for the query, see above.
    transfn.fn_expr = Some(unsafe { ::types_core::fmgr::FnExprErased::from_node_ref(carrier) });

    let scratch_layout =
        Layout::array::<NullableDatum>(num_inputs.max(1)).expect("ordered scratch layout");
    let scratch: NonNull<NullableDatum> = ::mcx::Allocator::allocate(&mcx, scratch_layout)
        .map_err(|_| mcx.oom(scratch_layout.size()))?
        .cast();
    // SAFETY: fresh allocation of num_inputs slots.
    unsafe {
        for i in 0..num_inputs {
            scratch.as_ptr().add(i).write(NullableDatum::null());
        }
    }
    let flag_layout = Layout::new::<bool>();
    let flag: NonNull<bool> = ::mcx::Allocator::allocate(&mcx, flag_layout)
        .map_err(|_| mcx.oom(flag_layout.size()))?
        .cast();
    // SAFETY: fresh allocation of the exact layout.
    unsafe { flag.write(false) };

    let datum_sort = num_inputs == 1 && num_sort_cols == 1;
    let (insert_slot, slot1, slot2) = if !datum_sort {
        (
            Some(exectuples::make_tuple_table_slot(
                mcx,
                TupleSlotKind::Virtual,
                Some(sortdesc.clone()),
            )),
            Some(exectuples::make_tuple_table_slot(
                mcx,
                TupleSlotKind::MinimalTuple,
                Some(sortdesc.clone()),
            )),
            (num_distinct_cols > 0).then(|| {
                exectuples::make_tuple_table_slot(
                    mcx,
                    TupleSlotKind::MinimalTuple,
                    Some(sortdesc.clone()),
                )
            }),
        )
    } else {
        (None, None, None)
    };

    let ospec = AggOrderedSpec {
        scratch,
        num_trans_inputs: num_trans_inputs as u16,
        flag,
        presorted: None,
    };
    debug_assert!(!presorted || num_distinct_cols > 0);
    let (input_byval, input_typlen) = {
        let a = sortdesc.attr(0);
        (a.attbyval, a.attlen)
    };
    Ok((
        PerTransSortData {
            transno,
            num_inputs,
            datum_sort,
            num_trans_inputs,
            num_distinct_cols,
            presorted,
            haslast: false,
            last_single: NullableDatum::null(),
            last_buf: PgVec::new_in(mcx),
            input_byval,
            input_typlen,
            sortdesc,
            sort_col_idx,
            sort_ops,
            sort_collations,
            sort_nulls_first,
            equalfn_one,
            equalfn_multi,
            transfn,
            agg_collation,
            wide_fcinfo,
            scratch,
            flag,
            sortstates: Vec::new(),
            insert_slot,
            slot1,
            slot2,
        },
        ospec,
    ))
}

// initialize_aggregate (nodeAgg.c) sortstate restart, one grouping set.
pub(crate) fn restart_pertrans_sortstates(
    pertrans_sort: &mut [PerTransSortData<'_>],
    setno: usize,
) -> PgResult<()> {
    for ps in pertrans_sort.iter_mut() {
        if ps.presorted {
            continue;
        }
        if ps.sortstates.len() <= setno {
            let grow = setno + 1 - ps.sortstates.len();
            ::mcx::std_vec_reserve("sort states", &mut ps.sortstates, grow)?;
            ps.sortstates.extend((0..grow).map(|_| None));
        }
        if let Some(old) = ps.sortstates[setno].take() {
            old.end();
        }
        let work_mem = init_small::globals::work_mem();
        ps.sortstates[setno] = Some(if ps.datum_sort {
            Tuplesort::begin_datum(
                ps.sortdesc.attr(0).atttypid,
                ps.sort_ops[0],
                ps.sort_collations[0],
                ps.sort_nulls_first[0],
                work_mem,
                TUPLESORT_NONE,
            )?
        } else {
            // SAFETY: lifetime erasure for the tuplesort API only.
            let desc: Rc<TupleDescData<'static>> =
                unsafe { core::mem::transmute(ps.sortdesc.clone()) };
            Tuplesort::begin_heap(
                desc,
                &ps.sort_col_idx,
                &ps.sort_ops,
                &ps.sort_collations,
                &ps.sort_nulls_first,
                work_mem,
                TUPLESORT_NONE,
            )?
        });
    }
    Ok(())
}

// initialize_aggregates (nodeAgg.c).
pub(super) fn initialize_aggregates<'mcx>(node: &mut AggStateData<'mcx>) -> PgResult<()> {
    restart_pertrans_sortstates(&mut node.pertrans_sort, 0)?;
    for (transno, init) in node.trans_init.iter().enumerate() {
        let typ = node.trans_typ[transno];
        let value = if !init.isnull && !typ.byval {
            // SAFETY: node-lifetime initval datum; agg_node is live, no &mut.
            unsafe {
                ::execexpr::agg_datum_copy(
                    node.agg_node.as_ref().aggcontext(),
                    init.value,
                    typ.len,
                )?
            }
        } else {
            init.value
        };
        // SAFETY: transno < the pergroup array's once-allocated length.
        unsafe {
            node.pergroup_base.as_ptr().add(transno).write(AggPerGroup {
                trans_value: value,
                trans_value_is_null: init.isnull,
                no_trans_value: init.isnull,
            });
        }
    }
    Ok(())
}
