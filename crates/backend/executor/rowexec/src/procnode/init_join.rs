//! ExecInitNode of joins, appends and set operations (execProcnode.c).

use super::*;

pub(crate) fn init_nest_loop<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let nl_plan = node.as_nest_loop().unwrap();
        let outer =
            exec_init_node(nl_plan.join.plan.lefttree, estate, eflags)?.unwrap_or_else(|| {
                panic!("ExecInitNestLoop (nodeNestloop.c): NestLoop without an outer plan")
            });
        // With no nestParams the inner rescans with unchanged params, so
        // request cheap rescans; with nestParams there is no point in
        // REWIND support at all in the inner child, because it will
        // always be rescanned with fresh parameter values — so C also
        // CLEARS a REWIND the parent passed down (ExecInitNestLoop,
        // nodeNestloop.c:298-301).
        let inner_eflags = if nl_plan.nestParams.is_nil() {
            eflags | ::types_slot::EXEC_FLAG_REWIND
        } else {
            eflags & !::types_slot::EXEC_FLAG_REWIND
        };
        let inner = exec_init_node(nl_plan.join.plan.righttree, estate, inner_eflags)?
            .unwrap_or_else(|| {
                panic!("ExecInitNestLoop (nodeNestloop.c): NestLoop without an inner plan")
            });
        let desc = crate::exec_type_from_tl(&nl_plan.join.plan.targetlist)?;
        let inner_desc =
            inner.exec_get_result_type(nl_plan.join.plan.righttree.unwrap().as_plan().unwrap())?;
        let state =
            ::nodenestloop::exec_init_nest_loop(nl_plan, estate, eflags, desc, &inner_desc)?;
        PlanStateNode::NestLoop(NestLoopNode {
            state,
            outer: ::mcx::alloc_in(mcx, outer)?,
            inner: ::mcx::alloc_in(mcx, inner)?,
        })
    })
}

pub(crate) fn init_hash_join<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let hj_plan = node.as_hash_join().unwrap();
        let outer_p = hj_plan.join.plan.lefttree.unwrap_or_else(|| {
            panic!("ExecInitHashJoin (nodeHashjoin.c): HashJoin without an outer plan")
        });
        let outer = exec_init_node(Some(outer_p), estate, eflags)?
            .expect("HashJoin outer plan initialized");
        let outer_desc = outer.exec_get_result_type(outer_p.as_plan().unwrap())?;

        // The inner is a Hash node; init its own child (the real inner scan).
        let hash_plan_node = hj_plan
            .join
            .plan
            .righttree
            .unwrap_or_else(|| {
                panic!("ExecInitHashJoin (nodeHashjoin.c): HashJoin without a Hash inner plan")
            })
            .as_hash()
            .unwrap_or_else(|| {
                panic!("ExecInitHashJoin (nodeHashjoin.c): HashJoin inner is not a Hash node")
            });
        let hash_child_p = hash_plan_node
            .plan
            .lefttree
            .unwrap_or_else(|| panic!("ExecInitHash (nodeHash.c): Hash without an outer plan"));
        let hash_child = exec_init_node(Some(hash_child_p), estate, eflags)?
            .expect("Hash child plan initialized");
        let inner_desc = hash_child.exec_get_result_type(hash_child_p.as_plan().unwrap())?;

        let result_desc = crate::exec_type_from_tl(&hj_plan.join.plan.targetlist)?;
        let (state, hash_state) = ::nodehashjoin::exec_init_hash_join(
            hj_plan,
            estate,
            eflags,
            result_desc,
            &outer_desc,
            inner_desc,
            |es, idesc, ihashfns, ohashfns, colls, strict, keep_nulls| {
                ::nodehash::exec_init_hash(
                    hash_plan_node,
                    es,
                    idesc,
                    ihashfns,
                    ohashfns,
                    colls,
                    strict,
                    keep_nulls,
                )
            },
        )?;
        PlanStateNode::HashJoin(::mcx::alloc_in(
            mcx,
            HashJoinNode {
                state,
                outer: ::mcx::alloc_in(mcx, outer)?,
                hash: ::mcx::alloc_in(
                    mcx,
                    HashSubNode {
                        state: hash_state,
                        child: ::mcx::alloc_in(mcx, hash_child)?,
                    },
                )?,
            },
        )?)
    })
}

pub(crate) fn init_merge_join<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let mj_plan = node.as_merge_join().unwrap();
        let outer_p = mj_plan.join.plan.lefttree.unwrap_or_else(|| {
            panic!("ExecInitMergeJoin (nodeMergejoin.c): MergeJoin without an outer plan")
        });
        let outer = exec_init_node(Some(outer_p), estate, eflags)?
            .expect("MergeJoin outer plan initialized");
        let inner_p = mj_plan.join.plan.righttree.unwrap_or_else(|| {
            panic!("ExecInitMergeJoin (nodeMergejoin.c): MergeJoin without an inner plan")
        });
        let inner_eflags = ::nodemergejoin::inner_child_eflags(eflags, mj_plan.skip_mark_restore);
        let inner = exec_init_node(Some(inner_p), estate, inner_eflags)?
            .expect("MergeJoin inner plan initialized");
        let outer_desc = outer.exec_get_result_type(outer_p.as_plan().unwrap())?;
        let inner_desc = inner.exec_get_result_type(inner_p.as_plan().unwrap())?;
        let result_desc = crate::exec_type_from_tl(&mj_plan.join.plan.targetlist)?;
        let inner_is_material = inner_p.node_tag() == NodeTag::T_Material;
        let state = ::nodemergejoin::exec_init_merge_join(
            mj_plan,
            estate,
            eflags,
            &outer_desc,
            &inner_desc,
            result_desc,
            inner_is_material,
        )?;
        PlanStateNode::MergeJoin(::mcx::alloc_in(
            mcx,
            MergeJoinNode {
                state,
                outer: ::mcx::alloc_in(mcx, outer)?,
                inner: ::mcx::alloc_in(mcx, inner)?,
            },
        )?)
    })
}

pub(crate) fn init_append<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let ap_plan = node.as_append().unwrap();
        let n_total = ap_plan.appendplans.len();
        let (prune_state, valid) = if ap_plan.part_prune_index >= 0 {
            let (ps, valid) = ::execpartition::pruning::exec_init_partition_exec_pruning(
                estate,
                n_total as i32,
                ap_plan.part_prune_index,
                &ap_plan.apprelids,
            )?;
            (ps.map(Box::new), valid)
        } else {
            let mut all = ::types_nodes::bitmapset::Bitmapset::empty();
            if n_total > 0 {
                ::partprune::bms_add_range(mcx, &mut all, 0, n_total as i32 - 1)?;
            }
            (None, all)
        };
        let mut substates: ::mcx::PgVec<'mcx, PlanStateNode<'mcx>> = ::mcx::PgVec::new_in(mcx);
        let mut subplan_origin: ::mcx::PgVec<'mcx, i32> = ::mcx::PgVec::new_in(mcx);
        let nvalid = valid.num_members() as usize;
        substates
            .try_reserve_exact(nvalid)
            .map_err(|_| mcx.oom(nvalid))?;
        subplan_origin
            .try_reserve_exact(nvalid)
            .map_err(|_| mcx.oom(nvalid))?;
        let mut asyncplans = ::types_nodes::bitmapset::Bitmapset::empty();
        let mut nasyncplans = 0i32;
        let mut i = valid.next_member(-1);
        while i >= 0 {
            let subplan = ap_plan.appendplans.nth(i as usize);
            // Record async subplans; under EvalPlanQual they are
            // treated as sync ones (C ExecInitAppend).
            if subplan.as_plan().expect("plan node").async_capable && !estate.es_epq_active {
                asyncplans.add_member(mcx, substates.len() as i32)?;
                nasyncplans += 1;
            }
            let state = exec_init_node(Some(subplan), estate, eflags)?
                .expect("Append subplan list holds plan nodes");
            substates.push(state);
            subplan_origin.push(i);
            i = valid.next_member(i);
        }
        let state = ::nodeappend::exec_init_append(
            ap_plan,
            estate,
            eflags,
            substates.len(),
            prune_state,
            asyncplans,
            nasyncplans,
        )?;
        let mut pending_chg = ::mcx::PgVec::new_in(mcx);
        ::mcx::pgvec_reserve(&mut pending_chg, substates.len())?;
        let none = ::types_nodes::bitmapset::Bitmapset::empty;
        pending_chg.extend(substates.iter().map(|_| none()));
        PlanStateNode::Append(::mcx::alloc_in(
            mcx,
            AppendNode {
                state,
                substates,
                subplan_origin,
                pending_chg,
            },
        )?)
    })
}

pub(crate) fn init_merge_append<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let ma_plan = node.as_merge_append().unwrap();
        let n_total = ma_plan.mergeplans.len();
        let (prune_state, valid) = if ma_plan.part_prune_index >= 0 {
            let (ps, valid) = ::execpartition::pruning::exec_init_partition_exec_pruning(
                estate,
                n_total as i32,
                ma_plan.part_prune_index,
                &ma_plan.apprelids,
            )?;
            (ps.map(Box::new), valid)
        } else {
            let mut all = ::types_nodes::bitmapset::Bitmapset::empty();
            if n_total > 0 {
                ::partprune::bms_add_range(mcx, &mut all, 0, n_total as i32 - 1)?;
            }
            (None, all)
        };
        let mut substates: ::mcx::PgVec<'mcx, PlanStateNode<'mcx>> = ::mcx::PgVec::new_in(mcx);
        let mut subplan_origin: ::mcx::PgVec<'mcx, i32> = ::mcx::PgVec::new_in(mcx);
        let nvalid = valid.num_members() as usize;
        substates
            .try_reserve_exact(nvalid)
            .map_err(|_| mcx.oom(nvalid))?;
        subplan_origin
            .try_reserve_exact(nvalid)
            .map_err(|_| mcx.oom(nvalid))?;
        let mut i = valid.next_member(-1);
        while i >= 0 {
            let subplan = ma_plan.mergeplans.nth(i as usize);
            let state = exec_init_node(Some(subplan), estate, eflags)?
                .expect("MergeAppend subplan list holds plan nodes");
            substates.push(state);
            subplan_origin.push(i);
            i = valid.next_member(i);
        }
        let state = ::nodemergeappend::exec_init_merge_append(
            ma_plan,
            estate,
            eflags,
            substates.len(),
            prune_state,
        )?;
        PlanStateNode::MergeAppend(::mcx::alloc_in(
            mcx,
            MergeAppendNode {
                state,
                substates,
                subplan_origin,
            },
        )?)
    })
}

pub(crate) fn init_set_op<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let so_plan = node.as_set_op().unwrap();
        let child_eflags = ::nodesetop::child_eflags(so_plan.strategy, eflags);
        let outer = exec_init_node(so_plan.plan.lefttree, estate, child_eflags)?
            .unwrap_or_else(|| panic!("ExecInitSetOp (nodeSetOp.c): SetOp without an outer plan"));
        let inner = exec_init_node(so_plan.plan.righttree, estate, child_eflags)?
            .unwrap_or_else(|| panic!("ExecInitSetOp (nodeSetOp.c): SetOp without an inner plan"));
        let outer_desc =
            outer.exec_get_result_type(so_plan.plan.lefttree.unwrap().as_plan().unwrap())?;
        let result_desc = crate::exec_type_from_tl(&so_plan.plan.targetlist)?;
        let state =
            ::nodesetop::exec_init_set_op(so_plan, estate, eflags, &outer_desc, result_desc)?;
        PlanStateNode::SetOp(::mcx::alloc_in(
            mcx,
            SetOpNode {
                state,
                outer,
                inner,
                outer_chg: ::types_nodes::bitmapset::Bitmapset::empty(),
                inner_chg: ::types_nodes::bitmapset::Bitmapset::empty(),
            },
        )?)
    })
}

pub(crate) fn init_recursive_union<'mcx>(
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<PlanStateNode<'mcx>> {
    Ok({
        let mcx = estate.es_query_cxt;
        let ru_plan = node.as_recursive_union().unwrap();
        let result_desc = crate::exec_type_from_tl(&ru_plan.plan.targetlist)?;
        // C order: the wtParam entry is published before child init.
        ::noderecursiveunion::exec_init_recursive_union_shared(ru_plan, estate, result_desc);
        let outer = exec_init_node(ru_plan.plan.lefttree, estate, eflags)?.unwrap_or_else(|| {
            panic!(
                "ExecInitRecursiveUnion (nodeRecursiveunion.c): RecursiveUnion \
             without an outer plan"
            )
        });
        let inner = exec_init_node(ru_plan.plan.righttree, estate, eflags)?.unwrap_or_else(|| {
            panic!(
                "ExecInitRecursiveUnion (nodeRecursiveunion.c): RecursiveUnion \
             without an inner plan"
            )
        });
        let outer_desc =
            outer.exec_get_result_type(ru_plan.plan.lefttree.unwrap().as_plan().unwrap())?;
        let state =
            ::noderecursiveunion::exec_init_recursive_union(ru_plan, estate, eflags, &outer_desc)?;
        PlanStateNode::RecursiveUnion(::mcx::alloc_in(
            mcx,
            RecursiveUnionNode {
                state,
                outer,
                inner,
            },
        )?)
    })
}
