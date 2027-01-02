use types_nodes::plannodes::PlannedStmt;

use super::*;

/// The statement's ModifyTable nodes.
pub fn writes(stmt: &PlannedStmt<'_>) -> Vec<i32> {
    let mut out = Vec::new(); // alloc: Cold
    for t in stmt
        .planTree
        .into_iter()
        .chain(stmt.subplans.iter().flatten())
    {
        walk(t, &mut |n, id| {
            if n.as_modify_table().is_some() {
                out.push(id); // alloc: Cold
            }
        });
    }
    out
}

/// The writes that run while node `id` does, or in a WITH query it reads first (by `start`).
pub fn writes_pulled(
    m: mcx::Mcx<'_>,
    stmt: &PlannedStmt<'_>,
    id: i32,
    start: &dyn Fn(i32) -> u64,
) -> Vec<i32> {
    let mut scans: Vec<(i32, i32)> = Vec::new(); // alloc: Cold
    for t in stmt
        .planTree
        .into_iter()
        .chain(stmt.subplans.iter().flatten())
    {
        walk(t, &mut |n, id| {
            scans.extend(n.as_cte_scan().map(|c| (c.ctePlanId, id))); // alloc: Cold
        });
    }
    let first = |plan: i32, scan: i32| {
        let of = scans.iter().filter(|s| s.0 == plan).map(|s| s.1);
        of.min_by_key(|&s| start(s)) == Some(scan)
    };
    let (mut todo, mut out) = (Vec::new(), Vec::new()); // alloc: Cold
    todo.extend(located(m, stmt, id).map(|(_, n)| n)); // alloc: Cold
    while let Some(t) = todo.pop() {
        walk(t, &mut |n, id| {
            if n.as_modify_table().is_some() {
                out.push(id); // alloc: Cold
            }
            let read = n.as_cte_scan().filter(|c| first(c.ctePlanId, id));
            let at = read.and_then(|c| usize::try_from(c.ctePlanId - 1).ok());
            todo.extend(at.and_then(|i| stmt.subplans.iter().nth(i).flatten()));
            // alloc: Cold
        });
    }
    out
}

fn walk<'a>(n: Node<'a>, of: &mut impl FnMut(Node<'a>, i32)) {
    crate::walk::stack_check(); // D3748
    if let Some(p) = n.as_plan() {
        of(n, p.plan_node_id);
    }
    children(n).for_each(|(c, _)| walk(c, of));
}
