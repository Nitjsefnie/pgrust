//! The expressions of a plan node, for the demand checker (its rule X) and for exec's `effects`.
use types_nodes::list::NodeList;
use types_nodes::Node;

/// Each expression plan node `q` names besides its target list.
pub fn each_expr<'p>(q: Node<'p>, f: &mut dyn FnMut(Node<'p>)) {
    let Some(p) = q.as_plan() else { return };
    let list = |l: &NodeList<'p>, f: &mut dyn FnMut(Node<'p>)| l.iter().for_each(&mut *f);
    list(&p.qual, f);
    if let Some(j) = q.as_nest_loop() {
        list(&j.join.joinqual, f);
        j.nestParams
            .iter()
            .for_each(|n| f(n.as_nest_loop_param().map_or(n, |p| p.paramval)));
    } else if let Some(j) = q.as_hash_join() {
        list(&j.join.joinqual, f);
        list(&j.hashclauses, f);
        list(&j.hashkeys, f);
    } else if let Some(j) = q.as_merge_join() {
        list(&j.join.joinqual, f);
        list(&j.mergeclauses, f);
    } else if let Some(h) = q.as_hash() {
        list(&h.hashkeys, f);
    } else if let Some(r) = q.as_result() {
        r.resconstantqual.into_iter().for_each(&mut *f);
    } else if let Some(l) = q.as_limit() {
        l.limitOffset
            .into_iter()
            .chain(l.limitCount)
            .for_each(&mut *f);
    } else if let Some(w) = q.as_window_agg() {
        w.startOffset
            .into_iter()
            .chain(w.endOffset)
            .for_each(&mut *f);
        list(&w.runCondition, f);
    } else if let Some(m) = q.as_memoize() {
        list(&m.param_exprs, f);
    }
}
