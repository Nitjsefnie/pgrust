//! Gather and Gather Merge without workers: the leader runs the whole plan below, as PostgreSQL does when no worker
//! starts. One reader's rows keep their order, so a Gather Merge merges nothing.

use ::executils::{EStateData, EcxtId, ExecSlotId};
use ::types_error::PgResult;
use ::types_nodes::bitmapset::Bitmapset;
use ::types_nodes::Node;

use crate::procnode::{exec_proc_node, with_eval_slots, PlanStateBase, PlanStateNode};

pub struct GatherState<'mcx> {
    pub ps: PlanStateBase<'mcx>,
    pub rescan_param: i32,
    /// C's outerPlan->chgParam, applied at the next pull.
    pub outer_chg: Bitmapset<'mcx>,
}

pub fn exec_init_gather<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    outer: &PlanStateNode<'mcx>,
) -> PgResult<GatherState<'mcx>> {
    let plan = node.as_plan().expect("plan node");
    let mcx = estate.es_query_cxt;
    let ecxt = estate.exec_assign_expr_context();
    let outer_plan = plan
        .lefttree
        .and_then(|p| p.as_plan())
        .expect("a Gather has an outer plan");
    let desc = outer.exec_get_result_type(outer_plan)?;
    let proj = ::execscan::exec_conditional_assign_projection_info(
        mcx,
        estate,
        &plan.targetlist,
        ::types_nodes::primnodes::OUTER_VAR as u32,
        &desc,
    )?;
    let result_desc = crate::exec_type_from_tl(&plan.targetlist)?;
    let (slot, proj) = proj.map_or((None, None), |p| (Some(p.pi_result_slot), Some(p.pi_state)));
    let rescan_param = node
        .as_gather()
        .map(|g| g.rescan_param)
        .or_else(|| node.as_gather_merge().map(|g| g.rescan_param));
    Ok(GatherState {
        ps: PlanStateBase {
            plan,
            ps_ExprContext: Some(ecxt),
            ps_ResultTupleDesc: Some(result_desc),
            ps_ResultTupleSlot: slot,
            ps_ProjInfo: proj,
            qual: None,
        },
        rescan_param: rescan_param.expect("a Gather or a Gather Merge"),
        outer_chg: Bitmapset::empty(),
    })
}

pub fn exec_gather<'mcx>(
    node: &mut GatherState<'mcx>,
    outer: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    crate::cfi()?;
    let ecxt: EcxtId = node.ps.ps_ExprContext.expect("a Gather has an ExprContext");
    estate.reset_expr_context(ecxt);
    if !node.outer_chg.is_empty() {
        let chg = core::mem::replace(&mut node.outer_chg, Bitmapset::empty());
        crate::execami::exec_re_scan_chg_forced(
            outer,
            node.ps.plan.lefttree.expect("a Gather has an outer plan"),
            estate,
            &chg,
        )?;
    }
    let Some(slot) = exec_proc_node(outer, estate)? else {
        return Ok(None);
    };
    let Some(proj) = node.ps.ps_ProjInfo.as_deref_mut() else {
        return Ok(Some(slot));
    };
    estate.ecxt_mut(ecxt).ecxt_outertuple = Some(slot);
    let result = node
        .ps
        .ps_ResultTupleSlot
        .expect("projection without result slot");
    if proj.has_subplan() || !proj.param_exec_deps().is_empty() {
        ::executils::exec_project_with_subplans(proj, estate, ecxt, result)?;
    } else {
        with_eval_slots(estate, ecxt, Some(result), |slots, result, mcx| {
            ::execexpr::exec_project(proj, slots, result.unwrap(), mcx)
        })?;
    }
    Ok(Some(result))
}

::mcx::forget_safe_struct!(GatherState<'_> { ps, rescan_param, outer_chg });
