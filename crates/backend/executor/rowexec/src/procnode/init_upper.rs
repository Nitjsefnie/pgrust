//! ExecInitNode of the nodes over one child (execProcnode.c).

use super::*;
use ::types_nodes::list::NodeList;
use ::types_nodes::plannodes::{Agg, Sort};

/// nodes.h AggStrategy.
const AGG_SORTED: u32 = 1;

pub(crate) fn init_result<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok(PlanStateNode::Result(exec_init_result(
        node.as_result().unwrap(),
        estate,
        eflags,
    )?))
}

pub(crate) fn init_project_set<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let state = exec_init_project_set(node.as_project_set().unwrap(), estate, eflags)?;
        PlanStateNode::ProjectSet(::mcx::alloc_in(estate.es_query_cxt, state)?)
    })
}

pub(crate) fn init_material<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let mat_plan = node.as_material().unwrap();
        let outer = exec_init_node(
            mat_plan.plan.lefttree,
            estate,
            ::nodematerial::child_eflags(eflags),
        )?
        .unwrap_or_else(|| {
            panic!("ExecInitMaterial (nodeMaterial.c): Material without an outer plan")
        });
        let result_desc = crate::exec_type_from_tl(&mat_plan.plan.targetlist)?;
        let state = ::nodematerial::exec_init_material(mat_plan, estate, eflags, result_desc)?;
        PlanStateNode::Material(::mcx::alloc_in(
            mcx,
            MaterialNode {
                state,
                outer: ::mcx::alloc_in(mcx, outer)?,
            },
        )?)
    })
}

pub(crate) fn init_memoize<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let memo_plan = node.as_memoize().unwrap();
        let outer = exec_init_node(
            memo_plan.plan.lefttree,
            estate,
            ::nodememoize::child_eflags(eflags),
        )?
        .unwrap_or_else(|| {
            panic!("ExecInitMemoize (nodeMemoize.c): Memoize without an outer plan")
        });
        let result_desc = crate::exec_type_from_tl(&memo_plan.plan.targetlist)?;
        let hashkeydesc = ::execmain::exec_type_from_expr_list(&memo_plan.param_exprs)?;
        let state =
            ::nodememoize::exec_init_memoize(memo_plan, estate, eflags, result_desc, hashkeydesc)?;
        PlanStateNode::Memoize(::mcx::alloc_in(
            mcx,
            MemoizeNode {
                state,
                outer: ::mcx::alloc_in(mcx, outer)?,
                outer_chg: ::types_nodes::bitmapset::Bitmapset::empty(),
            },
        )?)
    })
}

pub(crate) fn init_sort<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let sort_plan = node.as_sort().unwrap();
        let outer = exec_init_node(
            sort_plan.plan.lefttree,
            estate,
            ::nodesort::sort_child_eflags(eflags),
        )?
        .unwrap_or_else(|| panic!("ExecInitSort (nodeSort.c): Sort without an outer plan"));
        let outer_desc =
            outer.exec_get_result_type(sort_plan.plan.lefttree.unwrap().as_plan().unwrap())?;
        let result_desc = crate::exec_type_from_tl(&sort_plan.plan.targetlist)?;
        let state =
            ::nodesort::exec_init_sort(sort_plan, estate, eflags, &outer_desc, result_desc)?;
        PlanStateNode::Sort(SortNode {
            state,
            outer: ::mcx::alloc_in(estate.es_query_cxt, outer)?,
            outer_desc: Some(outer_desc),
        })
    })
}

pub(crate) fn init_incremental_sort<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let is_plan = node.as_incremental_sort().unwrap();
        // C keeps REWIND for the child; BACKWARD/MARK never reach here.
        let outer =
            exec_init_node(is_plan.sort.plan.lefttree, estate, eflags)?.unwrap_or_else(|| {
                panic!(
                    "ExecInitIncrementalSort (nodeIncrementalSort.c): \
             IncrementalSort without an outer plan"
                )
            });
        let outer_desc =
            outer.exec_get_result_type(is_plan.sort.plan.lefttree.unwrap().as_plan().unwrap())?;
        let result_desc = crate::exec_type_from_tl(&is_plan.sort.plan.targetlist)?;
        let state = ::nodeincrementalsort::exec_init_incremental_sort(
            is_plan,
            estate,
            eflags,
            &outer_desc,
            result_desc,
        )?;
        PlanStateNode::IncrementalSort(::mcx::alloc_in(mcx, IncrementalSortNode { state, outer })?)
    })
}

pub(crate) fn init_unique<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let uq_plan = node.as_unique().unwrap();
        let outer = exec_init_node(uq_plan.plan.lefttree, estate, eflags)?.unwrap_or_else(|| {
            panic!("ExecInitUnique (nodeUnique.c): Unique without an outer plan")
        });
        let outer_desc =
            outer.exec_get_result_type(uq_plan.plan.lefttree.unwrap().as_plan().unwrap())?;
        let result_desc = crate::exec_type_from_tl(&uq_plan.plan.targetlist)?;
        let state =
            ::nodeunique::exec_init_unique(uq_plan, estate, eflags, &outer_desc, result_desc)?;
        PlanStateNode::Unique(::mcx::alloc_in(mcx, UniqueNode { state, outer })?)
    })
}

pub(crate) fn init_group<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let g_plan = node.as_group().unwrap();
        let outer = exec_init_node(g_plan.plan.lefttree, estate, eflags)?
            .unwrap_or_else(|| panic!("ExecInitGroup (nodeGroup.c): Group without an outer plan"));
        let outer_desc =
            outer.exec_get_result_type(g_plan.plan.lefttree.unwrap().as_plan().unwrap())?;
        let result_desc = crate::exec_type_from_tl(&g_plan.plan.targetlist)?;
        let params = estate.param_bind();
        let (qual, proj) = ::executils::with_subplan_compile_env(estate, |env| -> PgResult<_> {
            let proj = ::execexpr::exec_build_projection_info_subplans(
                mcx,
                &g_plan.plan.targetlist,
                None,
                params,
                env,
            )?;
            let qual = ::execexpr::exec_init_qual_subplans(mcx, &g_plan.plan.qual, params, env)?;
            Ok((qual, proj))
        })?;
        let state = ::nodegroup::exec_init_group(
            g_plan,
            estate,
            eflags,
            &outer_desc,
            result_desc,
            qual,
            proj,
        )?;
        PlanStateNode::Group(::mcx::alloc_in(mcx, GroupNode { state, outer })?)
    })
}

pub(crate) fn init_limit<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let limit_plan = node.as_limit().unwrap();
        let outer = exec_init_node(limit_plan.plan.lefttree, estate, eflags)?
            .unwrap_or_else(|| panic!("ExecInitLimit (nodeLimit.c): Limit without an outer plan"));
        // WITH TIES needs the outer result type for its tie-equality
        // program (C: ExecGetResultType(outerPlanState)).
        let outer_desc = if limit_plan.limitOption
            == ::types_nodes::LimitOption::LIMIT_OPTION_WITH_TIES
        {
            Some(outer.exec_get_result_type(limit_plan.plan.lefttree.unwrap().as_plan().unwrap())?)
        } else {
            None
        };
        let state = ::nodelimit::exec_init_limit(limit_plan, estate, eflags, outer_desc.as_ref())?;
        PlanStateNode::Limit(LimitNode {
            state,
            outer: ::mcx::alloc_in(estate.es_query_cxt, outer)?,
        })
    })
}

pub(crate) fn init_lock_rows<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let lr_plan = node.as_lock_rows().unwrap();
        let outer_plan_node = lr_plan.plan.lefttree.unwrap_or_else(|| {
            panic!("ExecInitLockRows (nodeLockRows.c): LockRows without an outer plan")
        });
        let outer = exec_init_node(Some(outer_plan_node), estate, eflags)?
            .expect("ExecInitNode of a non-NULL outer plan");
        let outer_tlist = &outer_plan_node.as_plan().expect("plan node").targetlist;
        let state = ::nodelockrows::exec_init_lock_rows(lr_plan, estate, eflags, outer_tlist)?;
        // EvalPlanQualInit(epqstate, outerPlan, epq_arowmarks); the test
        // slots double as the mark slots (EvalPlanQualSlot).
        let epq = crate::epq::EpqState {
            plan: lr_plan.plan.lefttree,
            recheck: None,
            result_rti: state.lr_arowMarks.first().map_or(0, |a| a.rti),
            epq_param: lr_plan.epqParam,
            subplanstates: ::mcx::PgVec::new_in(estate.es_query_cxt),
            subplan_chg: ::mcx::PgVec::new_in(estate.es_query_cxt),
            param_subplans: ::mcx::PgVec::new_in(estate.es_query_cxt),
            param_vals: ::mcx::PgVec::new_in(estate.es_query_cxt),
            fresh_subplanstates: ::mcx::PgVec::new_in(estate.es_query_cxt),
        };
        PlanStateNode::LockRows(::mcx::alloc_in(
            estate.es_query_cxt,
            LockRowsNode {
                state,
                outer: ::mcx::alloc_in(estate.es_query_cxt, outer)?,
                epq,
            },
        )?)
    })
}

pub(crate) fn init_modify_table<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    let plan = node.as_modify_table().expect("a ModifyTable");
    let state = crate::modify::init(plan, estate, eflags)?;
    let state = ::mcx::alloc_in(estate.es_query_cxt, state)?;
    Ok(PlanStateNode::ModifyTable(state))
}

/// The hashed grouping `agg` with a DISTINCT aggregate, a plan only the compiled engine has (planner `hashed_distinct_admitted`),
/// as PostgreSQL's plan of it: the groups of a sorted input.
fn sorted_groups<'mcx>(agg: &'mcx Agg<'mcx>, mcx: Mcx<'mcx>) -> PgResult<Option<Node<'mcx>>> {
    if !agg.distinctHashed || agg.numCols == 0 {
        return Ok(None);
    }
    let input = agg
        .plan
        .lefttree
        .and_then(Node::as_plan)
        .expect("an Agg has an outer plan");
    let mut by = ::mcx::vec_with_capacity_in(mcx, agg.grpOperators.len())?;
    for &eq in agg.grpOperators {
        let lt = ::lsyscache::get_ordering_op_for_equality_op(eq, false)?;
        if lt == ::types_core::InvalidOid {
            return Err(Box::new(
                PgError::error("could not implement GROUP BY")
                    .with_sqlstate(ERRCODE_FEATURE_NOT_SUPPORTED)
                    .with_detail("Some of the datatypes only support hashing, while others only support sorting."),
            ));
        }
        by.push(lt);
    }
    let sort = Sort {
        plan: Plan {
            targetlist: input.targetlist.clone_in(mcx)?,
            qual: NodeList::nil(),
            lefttree: agg.plan.lefttree,
            righttree: None,
            initPlan: NodeList::nil(),
            extParam: input.extParam.clone_in(mcx)?,
            allParam: input.allParam.clone_in(mcx)?,
            ..*input
        },
        numCols: agg.numCols,
        sortColIdx: agg.grpColIdx,
        sortOperators: by.leak(),
        collations: agg.grpCollations,
        nullsFirst: ::mcx::vec_from_elem_in(mcx, false, agg.grpColIdx.len()).leak(),
        gravity_rewrite: None,
    };
    Ok(Some(Node::mk(
        mcx,
        Agg {
            plan: Plan {
                targetlist: agg.plan.targetlist.clone_in(mcx)?,
                qual: agg.plan.qual.clone_in(mcx)?,
                lefttree: Some(Node::mk(mcx, sort)?),
                righttree: None,
                initPlan: NodeList::nil(),
                extParam: agg.plan.extParam.clone_in(mcx)?,
                allParam: agg.plan.allParam.clone_in(mcx)?,
                ..agg.plan
            },
            aggstrategy: AGG_SORTED,
            aggParams: agg.aggParams.clone_in(mcx)?,
            groupingSets: NodeList::nil(),
            chain: NodeList::nil(),
            ..*agg
        },
    )?))
}

pub(crate) fn init_agg<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let agg_plan = node.as_agg().unwrap();
        let sorted = sorted_groups(agg_plan, mcx)?;
        let agg_plan = sorted.map_or(agg_plan, |n| n.as_agg().unwrap());
        let outer = match (sorted, agg_plan.plan.lefttree) {
            // the Sort is no node of the statement's plan: nothing counts it
            (Some(_), Some(sort)) => Some(init_sort(sort, estate, eflags)?),
            (_, input) => exec_init_node(input, estate, eflags)?,
        }
        .unwrap_or_else(|| panic!("ExecInitAgg (nodeAgg.c): Agg without an outer plan"));
        let desc = crate::exec_type_from_tl(&agg_plan.plan.targetlist)?;
        let outer_desc =
            outer.exec_get_result_type(agg_plan.plan.lefttree.unwrap().as_plan().unwrap())?;
        let agg = ::nodeagg::exec_init_agg(agg_plan, estate, eflags, desc, Some(outer_desc))?;
        PlanStateNode::Agg(::mcx::alloc_in(mcx, AggPlanState { agg, outer })?)
    })
}

pub(crate) fn init_window_agg<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let wa_plan = node.as_window_agg().unwrap();
        let outer = exec_init_node(wa_plan.plan.lefttree, estate, eflags)?.unwrap_or_else(|| {
            panic!("ExecInitWindowAgg (nodeWindowAgg.c): WindowAgg without an outer plan")
        });
        let outer_desc =
            outer.exec_get_result_type(wa_plan.plan.lefttree.unwrap().as_plan().unwrap())?;
        let result_desc = crate::exec_type_from_tl(&wa_plan.plan.targetlist)?;
        let state = ::nodewindowagg::exec_init_window_agg(
            wa_plan,
            estate,
            eflags,
            &outer_desc,
            result_desc,
        )?;
        PlanStateNode::WindowAgg(::mcx::alloc_in(mcx, WindowAggNode { state, outer })?)
    })
}
