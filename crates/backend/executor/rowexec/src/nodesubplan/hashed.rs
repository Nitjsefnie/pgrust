//! A SubPlan whose rows are hashed once (nodeSubplan.c, ExecHashSubPlan).

use super::*;

pub(crate) fn exec_hash_sub_plan<'mcx>(
    sstate: &mut SubPlanExprState<'mcx>,
    estate: &mut EStateData<'mcx>,
    ecxt: EcxtId,
    outer: Option<&mut SlotData<'mcx>>,
) -> PgResult<NullableDatum> {
    debug_assert!(sstate.par_param.is_empty());
    if !sstate.hashed.as_ref().unwrap().built {
        build_sub_plan_hash(sstate, estate)?;
    }
    let h = sstate.hashed.as_mut().unwrap();
    if !h.havehashrows && !h.havenullrows {
        return Ok(NullableDatum {
            value: Datum::from_bool(false),
            isnull: false,
        });
    }

    let lhs_slot = h.lhs_slot;
    {
        let proj_left = &mut h.proj_left;
        project_lhs_nested_subplans(proj_left, estate, ecxt, lhs_slot, outer)?;
    }

    let result = hash_sub_plan_probe(sstate, estate, lhs_slot);
    sstate.hashed.as_mut().unwrap().hashtempcxt.reset();
    result
}

// ExecHashSubPlan's probe tail, split out so the hashtempcxt reset above covers every return path.
pub(crate) fn hash_sub_plan_probe<'mcx>(
    sstate: &mut SubPlanExprState<'mcx>,
    estate: &mut EStateData<'mcx>,
    lhs_slot: ExecSlotId,
) -> PgResult<NullableDatum> {
    let mcx = estate.es_query_cxt;
    let h = sstate.hashed.as_mut().unwrap();
    let ncols = h.key_col_idx.len();
    let (no_nulls, all_nulls) = {
        let base = estate.slot(lhs_slot).base();
        let nulls = &base.tts_isnull[..ncols];
        (nulls.iter().all(|n| !*n), nulls.iter().all(|n| *n))
    };

    if no_nulls {
        if h.havehashrows {
            let found = if h.cross_type {
                let hash = hash_slot_lhs(h, estate, lhs_slot)?;
                find_exact_cross(h, estate, lhs_slot, hash)?
            } else {
                let ht = h.hashtable.as_mut().unwrap();
                // SAFETY: lhs_slot is estate-minted, distinct from the hash table's internals.
                let slot = unsafe { &mut *(estate.slot_mut(lhs_slot) as *mut SlotData<'mcx>) };
                let hash = ht.hash_slot(slot)?;
                ht.lookup(slot, hash, None, mcx)?.0.is_some()
            };
            if found {
                return Ok(NullableDatum {
                    value: Datum::from_bool(true),
                    isnull: false,
                });
            }
        }
        if h.havenullrows && find_partial_match(h, estate, lhs_slot, false)? {
            return Ok(NullableDatum {
                value: Datum::null(),
                isnull: true,
            });
        }
        return Ok(NullableDatum {
            value: Datum::from_bool(false),
            isnull: false,
        });
    }
    if h.hashnulls.is_none() {
        return Ok(NullableDatum {
            value: Datum::from_bool(false),
            isnull: false,
        });
    }
    if all_nulls
        || (h.havenullrows && find_partial_match(h, estate, lhs_slot, false)?)
        || (h.havehashrows && find_partial_match(h, estate, lhs_slot, true)?)
    {
        return Ok(NullableDatum {
            value: Datum::null(),
            isnull: true,
        });
    }
    Ok(NullableDatum {
        value: Datum::from_bool(false),
        isnull: false,
    })
}

pub(crate) fn build_sub_plan_hash<'mcx>(
    sstate: &mut SubPlanExprState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    let mcx = estate.es_query_cxt;
    debug_assert!(sstate.sub_link_type == SubLinkType::ANY_SUBLINK);
    {
        let plan_rows = sstate.plan.as_plan().expect("plan node").plan_rows;
        let h = sstate.hashed.as_mut().unwrap();
        let mut nbuckets = clamp_cardinality(plan_rows);
        h.table_ctx.reset();
        h.havehashrows = false;
        h.havenullrows = false;
        if let Some(ht) = h.hashtable.as_mut() {
            ht.reset();
        } else {
            let mut ht = ::execgrouping::build_tuple_hash_table(
                mcx,
                &h.desc_right,
                &h.key_col_idx,
                &h.tab_eq_funcoids,
                &h.tab_hash_funcs,
                &h.tab_collations,
                nbuckets,
                0,
                false,
            )?;
            // C BuildTupleHashTable's tempcxt = sstate->hashtempcxt, reset
            // after each lookup: probe-time detoasts of compressed by-ref
            // keys must not accumulate for the query's lifetime.
            // SAFETY: hashtempcxt lives in the leaked SubPlanExprState —
            // address-stable at build time (exec), dropped with the table
            // at executor end.
            unsafe { ht.set_temp_ctx_raw(h.hashtempcxt.mcx()) };
            h.hashtable = Some(ht);
        }
        if !h.unknown_eq_false {
            if h.key_col_idx.len() == 1 {
                nbuckets = 1;
            } else {
                nbuckets = (nbuckets / 16).max(1);
            }
            if let Some(ht) = h.hashnulls.as_mut() {
                ht.reset();
            } else {
                let mut ht = ::execgrouping::build_tuple_hash_table(
                    mcx,
                    &h.desc_right,
                    &h.key_col_idx,
                    &h.tab_eq_funcoids,
                    &h.tab_hash_funcs,
                    &h.tab_collations,
                    nbuckets,
                    0,
                    false,
                )?;
                // Same tempcxt install as the main table above.
                // SAFETY: same outlives/address-stability argument.
                unsafe { ht.set_temp_ctx_raw(h.hashtempcxt.mcx()) };
                h.hashnulls = Some(ht);
            }
        } else {
            h.hashnulls = None;
        }
        h.built = true;
    }

    // SAFETY: es_query_cxt-lifetime cell; exclusive by the take-out protocol.
    let cell = unsafe { &mut *sstate.ps_cell.as_ptr() };
    let mut ps = cell
        .take()
        .unwrap_or_else(|| panic!("recursive subplan execution (nodeSubplan.c)"));
    let result = build_sub_plan_hash_scan(sstate, &mut ps, estate);
    *cell = Some(ps);
    result
}

pub(crate) fn build_sub_plan_hash_scan<'mcx>(
    sstate: &mut SubPlanExprState<'mcx>,
    ps: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    let mcx = estate.es_query_cxt;
    let mut chg = core::mem::replace(&mut sstate.chg_param, Bitmapset::empty());
    let r = if chg.is_empty() {
        crate::execami::exec_re_scan(ps, estate)
    } else {
        crate::execami::exec_re_scan_with_chg(ps, sstate.plan, estate, &chg)
    };
    chg.clear();
    if !sstate.chg_param.is_empty() {
        chg.add_members(mcx, &sstate.chg_param)?;
    }
    sstate.chg_param = chg;
    r?;
    while let Some(slot_id) = exec_proc_node(ps, estate)? {
        load_param_ids(sstate, estate, slot_id);
        let h = sstate.hashed.as_mut().unwrap();
        let rhs_slot = h.rhs_slot;
        {
            let proj_right = &mut h.proj_right;
            let mut slots = ::execexpr::EvalSlots {
                scan: None,
                inner: None,
                outer: None,
            };
            let table = &mut estate.es_tupleTable;
            let rslot = &mut table[rhs_slot.0 as usize];
            exec_project(proj_right, &mut slots, rslot, mcx)?;
        }
        let ncols = h.key_col_idx.len();
        let no_nulls = {
            let base = estate.slot(rhs_slot).base();
            base.tts_isnull[..ncols].iter().all(|n| !*n)
        };
        let table_mcx = h.table_ctx.mcx();
        // SAFETY: rhs_slot is estate-minted and distinct from the hash tables' internals.
        let slot = unsafe {
            &mut *(&mut estate.es_tupleTable[rhs_slot.0 as usize] as *mut SlotData<'mcx>)
        };
        if no_nulls {
            let ht = h.hashtable.as_mut().unwrap();
            let hash = ht.hash_slot(slot)?;
            ht.lookup(slot, hash, Some(table_mcx), mcx)?;
            h.havehashrows = true;
        } else if let Some(ht) = h.hashnulls.as_mut() {
            let hash = ht.hash_slot(slot)?;
            ht.lookup(slot, hash, Some(table_mcx), mcx)?;
            h.havenullrows = true;
        }
        h.hashtempcxt.reset();
    }
    Ok(())
}

pub(crate) fn find_partial_match<'mcx>(
    h: &mut HashedSubPlanState<'mcx>,
    estate: &mut EStateData<'mcx>,
    lhs_slot: ExecSlotId,
    main_table: bool,
) -> PgResult<bool> {
    let mcx = estate.es_query_cxt;
    let ncols = h.key_col_idx.len();
    let ht = if main_table {
        h.hashtable.as_ref()
    } else {
        h.hashnulls.as_ref()
    }
    .expect("partial-match table exists");
    for ix in 0..ht.num_entries() as u32 {
        crate::cfi()?;
        h.hashtempcxt.reset();
        let tup = ht.entry_tuple(ix);
        // SAFETY: entry images live in table_ctx until the next rebuild.
        unsafe { exectuples::exec_store_minimal_tuple_ptr(&mut h.probe_slot, mcx, tup) };
        // SAFETY: lhs_slot is estate-minted, distinct from probe_slot (owned by the
        // SubPlanExprState, not in es_tupleTable).
        let lhs = unsafe {
            &mut *(&mut estate.es_tupleTable[lhs_slot.0 as usize] as *mut SlotData<'mcx>)
        };
        if !exec_tuples_unequal(
            h.hashtempcxt.mcx(),
            lhs,
            &mut h.probe_slot,
            ncols,
            &mut h.cur_eq_funcs,
            &h.tab_collations,
        )? {
            return Ok(true);
        }
    }
    Ok(false)
}

// execTuplesUnequal (nodeSubplan.c): true only if some non-null pair compares not-equal.
pub(crate) fn exec_tuples_unequal<'mcx>(
    temp_mcx: Mcx<'_>,
    slot1: &mut SlotData<'mcx>,
    slot2: &mut SlotData<'mcx>,
    ncols: usize,
    eqfuncs: &mut [FmgrInfo],
    collations: &[::types_core::Oid],
) -> PgResult<bool> {
    for i in (0..ncols).rev() {
        let att = i as i32 + 1;
        let mut null1 = false;
        let a1 = exectuples::slot_getattr(slot1, att, &mut null1);
        if null1 {
            continue;
        }
        let mut null2 = false;
        let a2 = exectuples::slot_getattr(slot2, att, &mut null2);
        if null2 {
            continue;
        }
        let flinfo = &mut eqfuncs[i];
        let mut fcinfo = LocalFcinfo::<2>::fresh(collations[i]);
        unsafe { fcinfo.set_result_mcx(temp_mcx) };
        fcinfo.args[0] = NullableDatum {
            value: a1,
            isnull: false,
        };
        fcinfo.args[1] = NullableDatum {
            value: a2,
            isnull: false,
        };
        let fn_addr = flinfo.fn_addr();
        let d = fn_addr(Some(flinfo), &mut fcinfo)?;
        if fcinfo.isnull {
            return Err(Box::new(PgError::error(format!(
                "function {} returned NULL",
                flinfo.fn_oid
            ))));
        }
        if !d.as_bool() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn clamp_cardinality(rows: f64) -> usize {
    if rows.is_nan() || rows < 1.0 {
        1
    } else if rows >= usize::MAX as f64 {
        usize::MAX
    } else {
        rows as usize
    }
}

// TupleHashTableHash over the LHS slot with C's lhs_hash_funcs (the probe side of
// FindTupleHashEntry).
pub(crate) fn hash_slot_lhs<'mcx>(
    h: &mut HashedSubPlanState<'mcx>,
    estate: &mut EStateData<'mcx>,
    lhs_slot: ExecSlotId,
) -> PgResult<u32> {
    let _mcx = estate.es_query_cxt;
    let ncols = h.key_col_idx.len();
    let slot = estate.slot_mut(lhs_slot);
    exectuples::slot_getsomeattrs(slot, ncols as i32);
    let mut hash: u32 = 0;
    for i in 0..ncols {
        let (v, isnull) = {
            let base = slot.base();
            (base.tts_values[i], base.tts_isnull[i])
        };
        if i > 0 {
            hash = hash.rotate_left(1);
        }
        if !isnull {
            let flinfo = &mut h.lhs_hash_funcs[i];
            let mut fcinfo = LocalFcinfo::<1>::fresh(h.tab_collations[i]);
            unsafe { fcinfo.set_result_mcx(h.hashtempcxt.mcx()) };
            fcinfo.args[0] = NullableDatum {
                value: v,
                isnull: false,
            };
            let fn_addr = flinfo.fn_addr();
            let d = fn_addr(Some(flinfo), &mut fcinfo)?;
            if i == 0 {
                hash = d.as_u32();
            } else {
                hash ^= d.as_u32();
            }
        } else if i == 0 {
            hash = 0;
        }
    }
    Ok(::hashfn::murmurhash32(hash))
}

pub(crate) fn find_exact_cross<'mcx>(
    h: &mut HashedSubPlanState<'mcx>,
    estate: &mut EStateData<'mcx>,
    lhs_slot: ExecSlotId,
    hash: u32,
) -> PgResult<bool> {
    let mcx = estate.es_query_cxt;
    let ncols = h.key_col_idx.len();
    let HashedSubPlanState {
        hashtable,
        probe_slot,
        cur_eq_funcs,
        tab_collations,
        hashtempcxt,
        ..
    } = h;
    let temp_mcx = hashtempcxt.mcx();
    let ht = hashtable.as_ref().expect("hashtable built");
    // SAFETY: lhs_slot is estate-minted, distinct from probe_slot and the hash table's internals.
    let lhs =
        unsafe { &mut *(&mut estate.es_tupleTable[lhs_slot.0 as usize] as *mut SlotData<'mcx>) };
    let found = ht.find_entry_with(hash, |ix| {
        let tup = ht.entry_tuple(ix);
        // SAFETY: entry images live in table_ctx until the next rebuild.
        unsafe { exectuples::exec_store_minimal_tuple_ptr(probe_slot, mcx, tup) };
        for i in (0..ncols).rev() {
            let att = i as i32 + 1;
            let mut n1 = false;
            let a1 = exectuples::slot_getattr(lhs, att, &mut n1);
            let mut n2 = false;
            let a2 = exectuples::slot_getattr(probe_slot, att, &mut n2);
            // Main-table entries and the probed LHS are all non-null here.
            debug_assert!(!n1 && !n2);
            let flinfo = &mut cur_eq_funcs[i];
            let mut fcinfo = LocalFcinfo::<2>::fresh(tab_collations[i]);
            unsafe { fcinfo.set_result_mcx(temp_mcx) };
            fcinfo.args[0] = NullableDatum {
                value: a1,
                isnull: false,
            };
            fcinfo.args[1] = NullableDatum {
                value: a2,
                isnull: false,
            };
            let fn_addr = flinfo.fn_addr();
            let d = fn_addr(Some(flinfo), &mut fcinfo)?;
            if fcinfo.isnull || !d.as_bool() {
                return Ok(false);
            }
        }
        Ok(true)
    })?;
    Ok(found.is_some())
}
