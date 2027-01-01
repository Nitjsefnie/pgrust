use types_nodes::plannodes::PlannedStmt;

use super::*;

/// The statement's ModifyTable, where it has one alone.
pub fn sole_write(stmt: &PlannedStmt<'_>) -> Option<i32> {
    fn walk(n: Node<'_>, of: &mut impl FnMut(i32)) {
        crate::walk::stack_check(); // D3748
        if let Some(p) = n.as_plan().filter(|_| n.as_modify_table().is_some()) {
            of(p.plan_node_id);
        }
        children(n).for_each(|(c, _)| walk(c, of));
    }
    let (mut first, mut count) = (None, 0);
    for t in stmt
        .planTree
        .into_iter()
        .chain(stmt.subplans.iter().flatten())
    {
        walk(t, &mut |id| {
            first = first.or(Some(id));
            count += 1;
        });
    }
    first.filter(|_| count == 1)
}
