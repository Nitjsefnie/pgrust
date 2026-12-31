use super::*;
use gravity_program::limits::NESTED_LANES;

pub fn map_stmt(b: &mut Builder<'_, '_>) -> Result<(), Refusal> {
    for n in b.stmt.subplans.iter().flatten() {
        if n.as_plan().is_none() {
            return Err(Refusal::shape(
                Kind::SubPlan,
                STMT_NODE,
                "a subplans entry that is not a plan node",
            ));
        }
    }
    few_init_plans(b.stmt)
}

/// `few_init_plans`' refusal: no other plan of the statement has fewer of them (exec's `plan_fit` asks for none).
pub const MANY_INIT_PLANS: &str = "more InitPlans than nested hosted lanes (D1036)";

/// D1036: lowering refuses a program with more on-demand runs than lanes, and each InitPlan that is no CTE's is one. Past
/// that many the statement is refused here, before a mapping whose time and memory grow with their square.
fn few_init_plans<'p>(stmt: &'p PlannedStmt<'p>) -> Result<(), Refusal> {
    let most = usize::from(NESTED_LANES);
    if stmt.subplans.iter().count() <= most {
        return Ok(());
    }
    let mut runs = 0;
    crate::rerun::each_plan_node(stmt, &mut |n| {
        let inits = n.as_plan().into_iter().flat_map(|p| p.initPlan.iter());
        runs += inits
            .filter_map(|s| s.as_sub_plan())
            .filter(|s| link_of(s.subLinkType) != SubLink::Cte)
            .count();
    });
    if runs > most {
        return Err(Refusal::shape(Kind::SubPlan, STMT_NODE, MANY_INIT_PLANS));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    const RESULT: &str = "{RESULT :plan.disabled_nodes 0 :plan.startup_cost 0 :plan.total_cost 0.01 :plan.plan_rows 1 :plan.plan_width 4 :plan.parallel_aware false :plan.parallel_safe false :plan.async_capable false :plan.plan_node_id @id :plan.targetlist ({TARGETENTRY :expr @expr :resno 1 :resname x :ressortgroupref 0 :resorigtbl 0 :resorigcol 0 :resjunk false}) :plan.qual <> :plan.lefttree <> :plan.righttree <> :plan.initPlan @inits :plan.extParam (b) :plan.allParam (b) :resconstantqual <>}";
    const INIT: &str = r"{SUBPLAN :subLinkType 4 :testexpr <> :paramIds <> :plan_id @id :plan_name InitPlan\ 1 :firstColType 23 :firstColTypmod -1 :firstColCollation 0 :useHashTable false :unknownEqFalse false :parallel_safe false :setParam (i @param) :parParam <> :args <> :startup_cost 0 :per_call_cost 0.01}";

    fn result(id: usize, expr: &str, inits: &str) -> String {
        let id = id.to_string(); // alloc: Cold
        let r = RESULT.replace("@id", &id).replace("@expr", expr); // alloc: Cold
        r.replace("@inits", inits) // alloc: Cold
    }

    /// A Result with `n` InitPlans that read one value each; whether it decomposes, or why not.
    fn with_inits(n: usize) -> Result<(), String> {
        let init = |i: usize| {
            let (id, param) = ((i + 1).to_string(), i.to_string()); // alloc: Cold
            INIT.replace("@id", &id).replace("@param", &param) // alloc: Cold
        };
        let null = "{CONST :consttype 23 :consttypmod -1 :constcollid 0 :constlen 4 :constbyval true :constisnull true :location 13 :constvalue <>}";
        let inits: Vec<String> = (0..n).map(init).collect(); // alloc: Cold
        let plans: Vec<String> = (0..n).map(|i| result(i + 1, null, "<>")).collect(); // alloc: Cold
        let types = " 23".repeat(n); // alloc: Cold
        let top = result(0, null, &format!("({})", inits.join(" "))); // alloc: Cold
        let text = format!("-- name: inits\n-- sql: select\n{{PLANNEDSTMT :commandType 1 :queryId 0 :planId 0 :hasReturning false :hasModifyingCTE false :canSetTag true :transientPlan false :dependsOnRole false :parallelModeNeeded false :jitFlags 0 :planTree {top} :partPruneInfos <> :rtable <> :unprunableRelids (b) :permInfos <> :resultRelations <> :appendRelations <> :subplans ({}) :rewindPlanIDs (b) :rowMarks <> :relationOids <> :invalItems <> :paramExecTypes (o{types}) :utilityStmt <> :stmt_location 0 :stmt_len 0}}\n", plans.join(" ")); // alloc: Cold
        let ctx = mcx::MemoryContext::new("inits");
        let fx = crate::corpus::load(ctx.mcx(), &text).unwrap();
        let arena = gravity_program::Arena::new(1 << 20);
        crate::decompose_in(arena.handle(), fx.stmt, &fx.facts, fx.mcx)
            .map(|_| ())
            .map_err(|e| format!("{e:?}")) // alloc: Cold
    }

    #[test]
    fn more_init_plans_than_lanes_are_refused_before_they_are_mapped() {
        with_inits(64).unwrap();
        let why = with_inits(65).unwrap_err();
        assert!(why.contains("D1036"), "{why}");
    }
}
