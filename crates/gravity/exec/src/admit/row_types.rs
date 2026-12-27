//! The column types a plan was made for against its relations as they stand (C: CheckVarSlotCompatibility at an
//! expression's first run, ExecCheckPlanOutput and ExecBuildUpdateProjection at a write's). The statement's locks keep
//! other sessions out, but its own user code (a function the planner folds, a statement between a portal's Bind and its
//! Execute) may alter a table after the plan's Vars were typed. The program reads a relation's cells by its attributes
//! and computes on them by the plan's types: where the two differ it would read an integer as a pointer. Run at every
//! admission that finds no filed program; a filed one's recorded reads hold its relations as they were checked.
use gravity_expr::nodes::tuple::row_type_mismatch;
use gravity_expr::nodes::var::check_desc;
use mcx::Mcx;
use types_core::Oid;
use types_error::{PgError, PgResult};
use types_nodes::list::{IntList, NodeList};
use types_nodes::nodes_enums::CmdType;
use types_nodes::parsenodes::RTEKind;
use types_nodes::plannodes::{ModifyTable, PlannedStmt};
use types_nodes::primnodes::INDEX_VAR;
use types_nodes::{Node, NodeTag};
use types_rel::Relation;
use types_storage::lock::NoLock;
use types_tuple::TupleDescData;

/// PostgreSQL's error for the first column of `pstmt` whose type is no longer its relation's.
pub fn check<'p>(pstmt: &'p PlannedStmt<'p>, mcx: Mcx<'_>) -> PgResult<()> {
    let mut c = Check { pstmt, mcx, open: Vec::new(), index: None }; // alloc: Cold
    let mut r = Ok(());
    // PostgreSQL's order: a MERGE checks its actions as it starts, any other write once its plan gave a row
    for pass in 0..3 {
        gravity_decompose::rerun::each_plan_node(pstmt, &mut |n| {
            if r.is_ok() {
                r = match (pass, n.as_modify_table()) {
                    (0, Some(m)) if m.operation == CmdType::CMD_MERGE => c.write(m),
                    (1, None) => c.node(n), // a write's own target list is its RETURNING, which `write` checks
                    (2, Some(m)) if m.operation != CmdType::CMD_MERGE => c.write(m),
                    _ => Ok(()),
                };
            }
        });
    }
    let mut closed = Ok(());
    for rel in c.open.into_iter().filter_map(|(_, rel)| rel) {
        closed = closed.and(rel.close(NoLock));
    }
    r.and(closed)
}

/// Whether every column of range table entry `varno` that `exprs` read has its type in `desc` (the point statements'
/// test: one relation; a decline there is raised by `check`).
pub fn fit(varno: i32, exprs: &NodeList<'_>, desc: &TupleDescData<'_>) -> bool {
    struct Fit<'a, 'd>(i32, &'a TupleDescData<'d>);
    impl<'p> nodes_core::NodeWalker<'p> for Fit<'_, '_> {
        fn visit(&mut self, n: Node<'p>) -> PgResult<bool> {
            match n.as_var() {
                Some(v) => Ok(v.varno == self.0 && v.varattno > 0 && !same(v.varattno, v.vartype, self.1)),
                None => nodes_core::expression_tree_walker(n, self),
            }
        }
    }
    let mut w = Fit(varno, desc);
    exprs.iter().all(|e| matches!(nodes_core::NodeWalker::visit(&mut w, e), Ok(false)))
}

/// Whether the values `exprs` have the types of the columns `cols` of `desc` they are written to.
pub fn targets_fit(exprs: &NodeList<'_>, cols: &[i16], desc: &TupleDescData<'_>) -> bool {
    let values = exprs.iter().filter_map(|t| t.as_target_entry());
    cols.iter().zip(values).all(|(&a, t)| same(a, nodes_core::expr_type(t.expr), desc))
}

fn same(attno: i16, typ: Oid, desc: &TupleDescData<'_>) -> bool {
    attno as i32 <= desc.natts && desc.attrs.get(attno as usize - 1).is_some_and(|a| !a.attisdropped && a.atttypid == typ)
}

struct Check<'p, 'm> {
    pstmt: &'p PlannedStmt<'p>,
    mcx: Mcx<'m>,
    /// The range table entries read so far: the relation, none for an entry that is no relation.
    open: Vec<(i32, Option<Relation<'m>>)>,
    /// The index columns of the index-only scan being walked.
    index: Option<&'p NodeList<'p>>,
}

impl<'p> nodes_core::NodeWalker<'p> for Check<'p, '_> {
    fn visit(&mut self, n: Node<'p>) -> PgResult<bool> {
        let Some(v) = n.as_var() else { return nodes_core::expression_tree_walker(n, self) };
        if v.varattno > 0 && v.varlevelsup == 0 {
            if v.varno > 0 {
                if let Some(rel) = self.rel(v.varno)? {
                    check_desc(v.varattno, v.vartype, &rel.rd_att)?;
                }
            } else if v.varno == INDEX_VAR {
                self.index_column(v.varattno, v.vartype)?;
            }
        }
        Ok(false)
    }
}

impl<'p, 'm> Check<'p, 'm> {
    fn rel(&mut self, varno: i32) -> PgResult<Option<&Relation<'m>>> {
        let i = match self.open.iter().position(|(n, _)| *n == varno) {
            Some(i) => i,
            None => {
                let at = varno as usize - 1;
                let rte = (at < self.pstmt.rtable.len()).then(|| self.pstmt.rtable.nth(at).as_range_tbl_entry()).flatten();
                let rel = match rte.filter(|r| r.rtekind == RTEKind::RTE_RELATION) {
                    Some(r) => Some(table::table_open(self.mcx, r.relid, NoLock)?),
                    None => None,
                };
                self.open.push((varno, rel)); // alloc: Cold
                self.open.len() - 1
            }
        };
        Ok(self.open[i].1.as_ref())
    }

    /// An index-only scan's column: its row is the index's (`indextlist`, typed when the index was read).
    fn index_column(&self, attno: i16, typ: Oid) -> PgResult<()> {
        let Some(list) = self.index else { return Ok(()) };
        let at = attno as usize - 1;
        match (at < list.len()).then(|| list.nth(at).as_target_entry()).flatten().map(|t| nodes_core::expr_type(t.expr)) {
            Some(has) if has != typ => Err(gravity_expr::nodes::var::wrong_type(attno, types_core::catalog::RECORDOID, has, typ)),
            _ => Ok(()),
        }
    }

    fn exprs(&mut self, l: &'p NodeList<'p>) -> PgResult<()> {
        for e in l.iter() {
            nodes_core::NodeWalker::visit(self, e)?;
        }
        Ok(())
    }

    fn node(&mut self, n: Node<'p>) -> PgResult<()> {
        let Some(p) = n.as_plan() else { return Ok(()) };
        self.index = n.as_index_only_scan().map(|s| &s.indextlist);
        self.exprs(&p.targetlist)?;
        self.exprs(&p.qual)?;
        match n.node_tag() {
            NodeTag::T_IndexScan => {
                let s = n.as_index_scan().unwrap();
                self.exprs(&s.indexqualorig)?;
                self.exprs(&s.indexorderbyorig)
            }
            NodeTag::T_IndexOnlyScan => self.exprs(&n.as_index_only_scan().unwrap().recheckqual),
            NodeTag::T_BitmapIndexScan => self.exprs(&n.as_bitmap_index_scan().unwrap().indexqualorig),
            NodeTag::T_BitmapHeapScan => self.exprs(&n.as_bitmap_heap_scan().unwrap().bitmapqualorig),
            _ => Ok(()),
        }
    }

    fn write(&mut self, m: &'p ModifyTable<'p>) -> PgResult<()> {
        let row = m.plan.lefttree.and_then(|s| s.as_plan()).map(|s| &s.targetlist);
        for (i, rti) in m.resultRelations.iter().enumerate() {
            let Some(rel) = self.rel(rti)? else { continue };
            let desc = &rel.rd_att;
            match (m.operation, row) {
                (CmdType::CMD_INSERT, Some(row)) if i == 0 => {
                    new_row(row, desc)?;
                    assigned(&m.onConflictSet, &m.onConflictCols, desc)?;
                }
                (CmdType::CMD_UPDATE, Some(row)) => {
                    if let Some(cols) = (i < m.updateColnosLists.len()).then(|| m.updateColnosLists.nth(i).as_int_list()).flatten() {
                        assigned(row, cols, desc)?;
                    }
                }
                (CmdType::CMD_MERGE, _) => {
                    let actions = (i < m.mergeActionLists.len()).then(|| m.mergeActionLists.nth(i).as_list()).flatten();
                    for a in actions.into_iter().flat_map(|l| l.iter()).filter_map(|a| a.as_merge_action()) {
                        match a.commandType {
                            // a partitioned target's new row is its root's
                            CmdType::CMD_INSERT => match self.rel(if m.rootRelation > 0 { m.rootRelation as i32 } else { rti })? {
                                Some(root) => new_row(&a.targetList, &root.rd_att)?,
                                None => {}
                            },
                            CmdType::CMD_UPDATE => {
                                if let Some(rel) = self.rel(rti)? {
                                    assigned(&a.targetList, &a.updateColnos, &rel.rd_att)?;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        for l in [&m.withCheckOptionLists, &m.returningLists, &m.onConflictSet, &m.mergeActionLists, &m.mergeJoinConditions] {
            self.exprs(l)?;
        }
        if let Some(w) = m.onConflictWhere {
            nodes_core::NodeWalker::visit(self, w)?;
        }
        Ok(())
    }
}

/// C `ExecCheckPlanOutput`: the values of a new row, one for each attribute.
fn new_row(row: &NodeList<'_>, desc: &TupleDescData<'_>) -> PgResult<()> {
    let mut n = 0usize;
    for t in row.iter().filter_map(|t| t.as_target_entry()).filter(|t| !t.resjunk) {
        let Some(a) = desc.attrs.get(n).filter(|_| (n as i32) < desc.natts) else {
            return Err(row_type_mismatch("Query has too many columns.".into())); // alloc: Cold
        };
        n += 1;
        if a.attisdropped || a.attgenerated != 0 {
            if !t.expr.as_const().is_some_and(|c| c.constisnull) {
                let what = if a.attisdropped { "dropped" } else { "generated" };
                return Err(row_type_mismatch(format!("Query provides a value for a {what} column at ordinal position {n}."))); // alloc: Cold
            }
        } else {
            value(a.atttypid, n as i32, t.expr)?;
        }
    }
    if n as i32 != desc.natts {
        return Err(row_type_mismatch("Query has too few columns.".into())); // alloc: Cold
    }
    Ok(())
}

/// C `ExecBuildUpdateProjection`'s tests: the values of the assigned columns `cols`.
fn assigned(row: &NodeList<'_>, cols: &IntList<'_>, desc: &TupleDescData<'_>) -> PgResult<()> {
    for (t, col) in row.iter().filter_map(|t| t.as_target_entry()).filter(|t| !t.resjunk).zip(cols.iter()) {
        let Some(a) = usize::try_from(col - 1).ok().and_then(|i| desc.attrs.get(i)).filter(|_| col <= desc.natts) else {
            return Err(row_type_mismatch("Query has too many columns.".into())); // alloc: Cold
        };
        if a.attisdropped {
            return Err(row_type_mismatch(format!("Query provides a value for a dropped column at ordinal position {col}."))); // alloc: Cold
        }
        value(a.atttypid, col, t.expr)?;
    }
    Ok(())
}

fn value(has: Oid, position: i32, e: Node<'_>) -> PgResult<()> {
    let wants = nodes_core::expr_type(e);
    if wants == has {
        return Ok(());
    }
    Err(mistyped(has, position, wants))
}

#[cold]
fn mistyped(has: Oid, position: i32, wants: Oid) -> Box<PgError> {
    let f = |o: Oid| format_type::format_type_be(o).unwrap_or_else(|_| o.to_string()); // alloc: Cold
    row_type_mismatch(format!("Table has type {} at ordinal position {position}, but query expects {}.", f(has), f(wants))) // alloc: Cold
}

#[cfg(test)]
mod tests {
    use super::*;
    use types_core::{INT4OID, TEXTOID};

    fn targets<'m>(m: Mcx<'m>, vals: &[Node<'m>]) -> NodeList<'m> {
        let mut l = NodeList::with_capacity(m, vals.len()).unwrap();
        for (i, v) in vals.iter().enumerate() {
            l.lappend(m, Node::mk_target_entry(m, *v, i as i16 + 1, None, false).unwrap()).unwrap();
        }
        l
    }

    /// A table (int, text, a dropped column) against plans made while its columns were something else.
    #[test]
    fn a_plan_of_other_columns_is_refused() {
        syscache_seams::lookup_pg_type_typcache_shape::set(|_| Ok(None)); // the message names a type by its OID
        let cx = mcx::MemoryContext::new("row_types");
        let m = cx.mcx();
        let mut desc = tupdesc::CreateTemplateTupleDesc(m, 3).unwrap();
        for (a, t) in desc.attrs.iter_mut().zip([INT4OID, TEXTOID, INT4OID]) {
            a.atttypid = t;
        }
        desc.attrs[2].attisdropped = true;
        let value = |t| Node::mk_const(m, t, -1, 0, 4, datum::Datum::from_i32(1), false, true).unwrap();
        let null = Node::mk_const(m, INT4OID, -1, 0, 4, datum::Datum::null(), true, true).unwrap();
        let var = |a, t| Node::mk_var(m, 1, a, t, -1, 0, 0).unwrap();
        let detail = |r: PgResult<()>| r.unwrap_err().detail.unwrap().to_string(); // alloc: Cold

        assert!(fit(1, &targets(m, &[var(1, INT4OID), var(2, TEXTOID)]), &desc));
        assert!(!fit(1, &targets(m, &[var(2, INT4OID)]), &desc), "an int that is a text now");
        assert!(!fit(1, &targets(m, &[var(3, INT4OID)]), &desc), "dropped");
        assert!(!fit(1, &targets(m, &[var(4, INT4OID)]), &desc), "past the end");
        assert!(fit(2, &targets(m, &[var(2, INT4OID)]), &desc), "another table's column");

        let (int, text) = (value(INT4OID), value(TEXTOID));
        assert!(new_row(&targets(m, &[int, text, null]), &desc).is_ok());
        assert_eq!(detail(new_row(&targets(m, &[int, int, null]), &desc)), "Table has type 25 at ordinal position 2, but query expects 23.");
        assert_eq!(detail(new_row(&targets(m, &[int, text, int]), &desc)), "Query provides a value for a dropped column at ordinal position 3.");
        assert_eq!(detail(new_row(&targets(m, &[int, text]), &desc)), "Query has too few columns.");
        assert_eq!(detail(new_row(&targets(m, &[int, text, null, int]), &desc)), "Query has too many columns.");

        let cols = |c: &[i32]| IntList::from_slice(m, c).unwrap();
        assert!(assigned(&targets(m, &[text, int]), &cols(&[2, 1]), &desc).is_ok());
        assert_eq!(detail(assigned(&targets(m, &[int]), &cols(&[2]), &desc)), "Table has type 25 at ordinal position 2, but query expects 23.");
        assert_eq!(detail(assigned(&targets(m, &[int]), &cols(&[3]), &desc)), "Query provides a value for a dropped column at ordinal position 3.");
        assert!(targets_fit(&targets(m, &[text]), &[2], &desc) && !targets_fit(&targets(m, &[int]), &[2], &desc));
    }
}
