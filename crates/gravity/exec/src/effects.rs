//! The effects home's lower layer in exec, one of its two (gravity_fn's fn/src/effects.rs is the other; lint HOME
//! effects lists decompose's home and these two, no more). The home reads PostgreSQL's own volatility reading of a plan
//! expression through it: `contain_volatile_functions` comes from the clauses crate, which exec links and decompose does
//! not.
use types_nodes::node_tree::Node;
use types_nodes::plannodes::PlannedStmt;

/// Whether `n` calls a VOLATILE function by PostgreSQL's contain_volatile_functions (optimizer/util/clauses.c), failing
/// closed (true) where that reading errors.
pub(crate) fn contains_volatile(n: Node<'_>) -> bool {
    clauses::contain_volatile_functions(n).unwrap_or(true)
}

/// Whether the plan of `pstmt` calls a VOLATILE function anywhere, so that a second run of it shows.
pub(crate) fn plan_volatile<'p>(pstmt: &'p PlannedStmt<'p>) -> bool {
    let mut found = false;
    let mut see = |n: Node<'p>| found = found || contains_volatile(n);
    gravity_decompose::rerun::each_plan_node(pstmt, &mut |n| {
        n.as_plan()
            .into_iter()
            .flat_map(|p| p.targetlist.iter())
            .for_each(&mut see);
        gravity_decompose::facts::demand::census::each_expr(n, &mut see);
        n.as_function_scan()
            .into_iter()
            .flat_map(|f| f.functions.iter())
            .for_each(&mut see);
        n.as_values_scan()
            .into_iter()
            .flat_map(|v| v.values_lists.iter())
            .for_each(&mut see);
        n.as_table_func_scan()
            .into_iter()
            .for_each(|t| t.tablefunc.into_iter().for_each(&mut see));
        n.as_sample_scan()
            .into_iter()
            .for_each(|t| t.tablesample.into_iter().for_each(&mut see));
    });
    found
}
