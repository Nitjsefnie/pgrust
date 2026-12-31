//! InitPlans whose parameters changed (execAmi.c, ExecReScan).

use super::*;

/// `ExecReScan` with a non-NULL chgParam (execAmi.c).
#[cold]
#[inline(never)]
pub(crate) fn rescan_mark_initplans<'mcx>(
    base: &'mcx types_nodes::plannodes::Plan<'mcx>,
    estate: &mut EStateData<'mcx>,
    chg: &types_nodes::bitmapset::Bitmapset<'mcx>,
    scratch: &mut types_nodes::bitmapset::Bitmapset<'mcx>,
    owned: &mut bool,
) -> PgResult<()> {
    for sp_node in base.initPlan.iter() {
        let sp = sp_node.as_sub_plan().expect("initPlan cell is a SubPlan");
        let init_plan = estate
            .es_plannedstmt
            .expect("es_plannedstmt set before rescan")
            .subplans
            .nth((sp.plan_id - 1) as usize)
            .expect("initPlan references a transferred subplan");
        let init_base = init_plan.as_plan().expect("plan node");
        let idx = (sp.plan_id - 1) as usize;
        // ExecReScanSetParamPlan: setParams join chgParam.
        let is_cte = sp.subLinkType == ::types_nodes::primnodes::SubLinkType::CTE_SUBLINK;
        if !is_cte {
            if !init_base.extParam.is_empty() {
                let parm = if *owned { &*scratch } else { chg };
                let mcx = estate.es_query_cxt;
                let mut x = parm.next_member(-1);
                while x >= 0 {
                    if init_base.allParam.is_member(x) {
                        estate.es_subplan_chg[idx].add_member(mcx, x)?;
                    }
                    x = parm.next_member(x);
                }
            }
            if estate.es_subplan_chg[idx].is_empty() {
                continue;
            }
        } else {
            if !(if *owned { &*scratch } else { chg }).overlap(&init_base.extParam) {
                continue;
            }
            // nodeCtescan drives this subplan itself: the eager rescan is
            // the same rescan one call earlier.

            let cell = estate.es_subplanstates[(sp.plan_id - 1) as usize];
            // SAFETY: cell installed by InitPlan on this estate.
            let slot = unsafe { &mut *cell.0.cast::<Option<PlanStateNode<'mcx>>>().as_ptr() };
            let mut ps = slot
                .take()
                .unwrap_or_else(|| panic!("recursive initplan execution (nodeSubplan.c)"));
            let r = exec_re_scan_with_chg(
                &mut ps,
                init_plan,
                estate,
                if *owned { &*scratch } else { chg },
            );
            *slot = Some(ps);
            r?;
            for pid in sp.setParam.iter() {
                if let Some(shared) = estate.cte_shared_slot(pid as usize).as_mut() {
                    shared.producer_chg = true;
                }
            }
        }
        let mcx = estate.es_query_cxt;
        if !*owned {
            scratch.replace_members(mcx, chg)?;
            *owned = true;
        }
        for pid in sp.setParam.iter() {
            if !is_cte {
                estate.es_param_exec_vals[pid as usize].exec_plan = true;
                debug_assert!(estate.es_param_subplans[pid as usize].is_some());
            }
            scratch.add_member(mcx, pid)?;
        }
    }
    Ok(())
}
