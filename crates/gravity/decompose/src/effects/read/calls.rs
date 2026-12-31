use types_nodes::Node;

use super::{of_call, of_node, Cx};

/// contain_volatile_functions: the calls `n` names, not what they run.
pub fn calls_volatile<'p>(cx: &Cx<'_, 'p>, n: Node<'p>) -> bool {
    struct Calls<'a, 'c, 'p>(&'a Cx<'c, 'p>);
    impl<'p> nodes_core::NodeWalker<'p> for Calls<'_, '_, 'p> {
        fn visit(&mut self, n: Node<'p>) -> types_error::PgResult<bool> {
            let named = n
                .as_window_func()
                .map(|w| w.winfnoid)
                .or_else(|| n.as_aggref().map(|a| a.aggfnoid));
            let volatile = match named {
                Some(f) => of_call(self.0.cat, f).acts,
                None => {
                    n.as_coerce_to_domain().is_none()
                        && n.as_sub_plan().is_none()
                        && of_node(self.0, n).acts
                }
            };
            Ok(volatile || nodes_core::expression_tree_walker(n, self)?)
        }
    }
    nodes_core::NodeWalker::visit(&mut Calls(cx), n).unwrap_or(true)
}
