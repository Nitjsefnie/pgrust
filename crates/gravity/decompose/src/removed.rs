//! Plan nodes no compiled program runs: a Foreign Scan, a write into a foreign table (an INSERT into one has no Foreign
//! Scan: ModifyTable writes it through its wrapper) and a Custom Scan. exec's admission asks before the plan is
//! decomposed (exec admit/removed.rs). The plan's nodes decide, not its range table: a foreign partition the planner
//! pruned is in no node.
use types_nodes::parsenodes::{RTEKind, RangeTblEntry};
use types_nodes::plannodes::PlannedStmt;
use types_nodes::NodeTag;

/// What `find` names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removed {
    /// A Foreign Scan, or a result relation that is a foreign table.
    Foreign,
    /// A Custom Scan, wherever it stands.
    CustomScan,
}

/// Whether the statement (its plan tree, each subplan's, its result relations) holds a Custom Scan, else a foreign table.
pub fn find<'p>(stmt: &'p PlannedStmt<'p>) -> Option<Removed> {
    let mut found = stmt.resultRelations.iter().any(|rti| rte(stmt, rti).is_some_and(foreign)).then_some(Removed::Foreign);
    crate::rerun::each_plan_node(stmt, &mut |n| match n.node_tag() {
        NodeTag::T_CustomScan => found = Some(Removed::CustomScan),
        NodeTag::T_ForeignScan => found = found.or(Some(Removed::Foreign)),
        _ => {}
    });
    found
}

fn rte<'p>(stmt: &'p PlannedStmt<'p>, rti: i32) -> Option<&'p RangeTblEntry<'p>> {
    let i = usize::try_from(rti).ok()?.checked_sub(1)?;
    (i < stmt.rtable.len()).then(|| stmt.rtable.nth(i).as_range_tbl_entry()).flatten()
}

/// pg_class.h `RELKIND_FOREIGN_TABLE`.
const RELKIND_FOREIGN_TABLE: u8 = b'f';

fn foreign(r: &RangeTblEntry<'_>) -> bool {
    r.rtekind == RTEKind::RTE_RELATION && r.relkind == RELKIND_FOREIGN_TABLE
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcx::Mcx;
    use types_nodes::nodes_enums::CmdType;
    use types_nodes::Node;
    use types_nodes::list::{IntList, NodeList, OptNodeList};
    use types_nodes::plannodes::{CustomScan, ForeignScan, Plan, Scan, SeqScan};

    /// A statement over range table [heap 16400, foreign 16401]: `plan`, `subplans`, result relations `results`.
    fn stmt<'a>(m: Mcx<'a>, plan: Node<'a>, subplans: &[Node<'a>], results: &[i32]) -> PlannedStmt<'a> {
        let heap = RangeTblEntry { rtekind: RTEKind::RTE_RELATION, relid: 16400, relkind: b'r', ..Default::default() };
        let ft = RangeTblEntry { rtekind: RTEKind::RTE_RELATION, relid: 16401, relkind: RELKIND_FOREIGN_TABLE, ..Default::default() };
        let rtable = NodeList::from_slice(m, &[Node::mk(m, heap).unwrap(), Node::mk(m, ft).unwrap()]).unwrap();
        let cmd = if results.is_empty() { CmdType::CMD_SELECT } else { CmdType::CMD_INSERT };
        PlannedStmt { planTree: Some(plan), rtable, subplans: OptNodeList::from_slice(m, &subplans.iter().map(|&n| Some(n)).collect::<Vec<_>>()).unwrap(), resultRelations: IntList::from_slice(m, results).unwrap(), commandType: cmd, ..Default::default() }
    }

    /// `find` over `s`, borrowed for its own lifetime (the statement leaks: a test's few bytes).
    fn run(s: PlannedStmt<'_>) -> Option<Removed> {
        find(Box::leak(Box::new(s))) // alloc: Cold
    }

    fn scan<'a>(id: i32, scanrelid: u32) -> Scan<'a> {
        Scan { plan: Plan { plan_node_id: id, ..Default::default() }, scanrelid }
    }

    /// A Foreign Scan in the plan tree or a subplan's, and a foreign result relation, are named, and a Custom Scan before them; heap scans over a range
    /// table that holds a foreign table (a leaf the planner pruned) are not.
    #[test]
    fn foreign_scans_and_foreign_targets() {
        let ctx = mcx::MemoryContext::new("removed-test");
        let m = ctx.mcx();
        let seq = || Node::mk(m, SeqScan { scan: scan(1, 1), ..Default::default() }).unwrap();
        let fs = |op| Node::mk(m, ForeignScan { scan: scan(2, 2), operation: op, ..Default::default() }).unwrap();
        assert_eq!(run(stmt(m, seq(), &[], &[])), None, "a heap scan beside a pruned foreign leaf");
        assert_eq!(run(stmt(m, fs(CmdType::CMD_SELECT), &[], &[])), Some(Removed::Foreign));
        assert_eq!(run(stmt(m, seq(), &[fs(CmdType::CMD_UPDATE)], &[])), Some(Removed::Foreign), "a subplan's tree");
        assert_eq!(run(stmt(m, seq(), &[], &[2])), Some(Removed::Foreign), "an INSERT into a foreign table");
        assert_eq!(run(stmt(m, seq(), &[], &[1])), None, "an INSERT into a heap table");
        let custom = Node::mk(m, CustomScan { scan: scan(3, 1), ..Default::default() }).unwrap();
        assert_eq!(run(stmt(m, custom, &[fs(CmdType::CMD_SELECT)], &[2])), Some(Removed::CustomScan), "beside foreign tables");
    }
}
