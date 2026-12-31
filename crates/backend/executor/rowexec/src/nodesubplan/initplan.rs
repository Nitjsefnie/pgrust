//! InitPlans, run once when their value is first read (nodeSubplan.c, ExecSetParamPlan).

use super::*;

// ExecSetParamPlan (nodeSubplan.c), EXISTS/EXPR arms.
pub(crate) fn exec_set_param_plan<'mcx>(
    sstate: &SubPlanState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    // SAFETY: es_query_cxt-lifetime cell; exclusive by the take-out protocol
    // (a nested take of the same cell panics below).
    let cell = unsafe { &mut *sstate.ps_cell.as_ptr() };
    let mut ps = cell
        .take()
        .unwrap_or_else(|| panic!("recursive initplan execution (nodeSubplan.c)"));

    let saved_dir = estate.es_direction;
    estate.es_direction = ScanDirection::ForwardScanDirection;

    // ExecProcNode's chgParam check: the rescan execami deferred.
    let idx = (sstate.plan_id - 1) as usize;
    let result = if estate.es_subplan_chg[idx].is_empty() {
        Ok(())
    } else {
        let chg = core::mem::replace(
            &mut estate.es_subplan_chg[idx],
            ::types_nodes::bitmapset::Bitmapset::empty(),
        );
        let plan = estate
            .es_plannedstmt
            .expect("es_plannedstmt set before ExecSetParamPlan")
            .subplans
            .nth(idx)
            .expect("initplan references a transferred subplan");
        crate::execami::exec_re_scan_with_chg(&mut ps, plan, estate, &chg)
    }
    .and_then(|()| run_subplan(sstate, &mut ps, estate));

    estate.es_direction = saved_dir;
    *cell = Some(ps);
    result
}

pub(crate) fn run_subplan<'mcx>(
    sstate: &SubPlanState<'mcx>,
    ps: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    // C frees the previous curTuple/curArray before storing the new one
    // (nodeSubplan.c:1177, 1208): the copies live on a per-initplan context
    // reset at every evaluation.
    estate.reset_expr_context(sstate.cur_ecxt);
    let cur: *const ::mcx::MemoryContext = estate.ecxt(sstate.cur_ecxt).per_tuple_mcx().context();
    // SAFETY: the context object outlives the plan (reset-only).
    let mcx: Mcx<'mcx> = unsafe { &*cur }.mcx();
    let mut found = false;
    let mut values: PgVec<'mcx, NullableDatum> = PgVec::new_in(mcx);
    let mut astate = if sstate.sub_link_type == SubLinkType::ARRAY_SUBLINK {
        Some(::arrayfuncs::build::init_array_result_any(
            mcx,
            sstate.first_col_type,
            true,
        )?)
    } else {
        None
    };

    while let Some(slot_id) = exec_proc_node(ps, estate)? {
        match sstate.sub_link_type {
            SubLinkType::EXISTS_SUBLINK => {
                found = true;
                break;
            }
            SubLinkType::ARRAY_SUBLINK => {
                found = true;
                let slot = estate.slot_mut(slot_id);
                let mut disnull = false;
                let dvalue = exectuples::slot_getattr(slot, 1, &mut disnull);
                astate = Some(::arrayfuncs::build::accum_array_result_any(
                    mcx,
                    astate.take(),
                    dvalue,
                    disnull,
                    sstate.first_col_type,
                )?);
            }
            SubLinkType::EXPR_SUBLINK
            | SubLinkType::ROWCOMPARE_SUBLINK
            | SubLinkType::MULTIEXPR_SUBLINK => {
                if found {
                    return Err(too_many_rows("ExecSetParamPlan"));
                }
                found = true;
                values.clear();
                let slot = estate.slot_mut(slot_id);
                for col in 0..sstate.set_param.len() {
                    let (attlen, attbyval) = {
                        let desc = slot
                            .base()
                            .tts_tupleDescriptor
                            .as_ref()
                            .expect("subplan result slot has a descriptor");
                        (desc.attrs[col].attlen, desc.attrs[col].attbyval)
                    };
                    let mut vnull = false;
                    let v = exectuples::slot_getattr(slot, col as i32 + 1, &mut vnull);
                    let v = if vnull || attbyval {
                        v
                    } else {
                        datum_copy_in(mcx, v, attlen)?
                    };
                    values.push(NullableDatum {
                        value: v,
                        isnull: vnull,
                    });
                }
            }
            other => unreachable!("{other:?} initplan is loud at init"),
        }
    }

    match sstate.sub_link_type {
        SubLinkType::EXISTS_SUBLINK => {
            let prm = &mut estate.es_param_exec_vals[sstate.set_param[0] as usize];
            prm.exec_plan = false;
            prm.value = Datum::from_bool(found);
            prm.isnull = false;
        }
        SubLinkType::ARRAY_SUBLINK => {
            let bytes = ::arrayfuncs::build::make_array_result_any(
                mcx,
                &astate.expect("astate initialized"),
            )?;
            let prm = &mut estate.es_param_exec_vals[sstate.set_param[0] as usize];
            prm.exec_plan = false;
            prm.value = Datum::from_usize(bytes.leak().as_ptr() as usize);
            prm.isnull = false;
        }
        SubLinkType::EXPR_SUBLINK
        | SubLinkType::ROWCOMPARE_SUBLINK
        | SubLinkType::MULTIEXPR_SUBLINK => {
            for (i, &pid) in sstate.set_param.iter().enumerate() {
                let prm = &mut estate.es_param_exec_vals[pid as usize];
                prm.exec_plan = false;
                if found {
                    prm.value = values[i].value;
                    prm.isnull = values[i].isnull;
                } else {
                    prm.value = Datum::null();
                    prm.isnull = true;
                }
            }
        }
        other => unreachable!("{other:?} initplan is loud at init"),
    }
    Ok(())
}
