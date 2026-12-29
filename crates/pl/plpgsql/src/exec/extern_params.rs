use super::*;

// Dnos with a Param in the analyzed tree.
struct ExternParamDnos(Vec<Dno>);

impl<'mcx> nodes_core::NodeWalker<'mcx> for ExternParamDnos {
    fn visit(&mut self, node: types_nodes::Node<'mcx>) -> PgResult<bool> {
        if let Some(p) = node.as_param() {
            let dno = p.paramid - 1;
            if p.paramkind == types_nodes::primnodes::ParamKind::PARAM_EXTERN
                && !self.0.contains(&dno)
            {
                self.0.push(dno);
            }
            return Ok(false);
        }
        if let Some(q) = node.as_query() {
            return nodes_core::query_tree_walker(q, self, 0);
        }
        nodes_core::expression_tree_walker(node, self)
    }

    fn visit_query_ref(&mut self, q: &'mcx types_nodes::parsenodes::Query<'mcx>) -> PgResult<bool> {
        nodes_core::query_tree_walker(q, self, 0)
    }
}

pub(super) fn referenced_param_dnos<'mcx>(
    queries: &[types_nodes::parsenodes::Query<'mcx>],
) -> PgResult<Vec<Dno>> {
    let mut w = ExternParamDnos(Vec::new());
    for q in queries {
        nodes_core::query_tree_walker(q, &mut w, 0)?;
    }
    Ok(w.0)
}

// transformPLAssignStmt resolves the assignment target first; C fetches it only where a Param reads it.
pub(super) fn drop_unread_assign_target<'mcx>(
    paramnos: &mut Vec<Dno>,
    queries: &[types_nodes::parsenodes::Query<'mcx>],
) -> PgResult<()> {
    if let Some(&target) = paramnos.first() {
        if !referenced_param_dnos(queries)?.contains(&target) {
            paramnos.retain(|&d| d != target);
        }
    }
    Ok(())
}
