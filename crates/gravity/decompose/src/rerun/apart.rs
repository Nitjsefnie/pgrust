use types_nodes::NodeTag;

use super::{each_plan_node, writes, Found, Walk};
use crate::effects::{accepted, Cx, Denied, Effects, Licence, Volatility};

/// The statement's calls, its writes left out.
fn calls(cx: &Cx<'_, '_>) -> Option<Found> {
    let s = cx.stmt?;
    let mut w = Walk::new(Some(s), cx.cat, cx.arena);
    w.seen.extend(writes(s)); // alloc: Cold
    for n in s.planTree.into_iter().chain(s.subplans.iter().flatten()) {
        match n
            .as_plan()
            .filter(|_| n.node_tag() == NodeTag::T_ModifyTable)
        {
            Some(p) => {
                w.list(&p.targetlist);
                w.list(&p.initPlan);
                p.lefttree.into_iter().for_each(|c| w.plan(c));
            }
            None => w.plan(n),
        }
    }
    Some(w.found)
}

/// A writing CTE runs to its end anyway: ahead, only the order of writes moves. `apart`: no target shows it.
pub fn writes_apart(cx: &Cx<'_, '_>, apart: bool) -> Result<Licence, Denied> {
    let (Some(s), Some(c)) = (cx.stmt.filter(|_| apart), calls(cx)) else {
        return Err(Denied);
    };
    let mut lock = false;
    each_plan_node(s, &mut |n| lock |= n.node_tag() == NodeTag::T_LockRows);
    if lock || c.may_write || c.volatility == Volatility::Volatile {
        return Err(Denied);
    }
    accepted(Effects::RAISES, c.user_call)
}
