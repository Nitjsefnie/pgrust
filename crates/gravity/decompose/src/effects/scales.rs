use super::denying;
use crate::rerun::{each_node, each_plan_node};
use core::cell::Cell;
use types_nodes::{plannodes::PlannedStmt, Node};

/// The catalog's scale or statistics do not hold.
pub const OFF_SCALE: [&str; 3] = [
    "gravity: a numeric value the mantissa fold cannot read (a toasted or unscaled image)",
    "gravity: a numeric value the mantissa fold cannot read (an unscaled image)",
    gravity_abi::status::TOO_MANY_GROUPS,
];

leader_tls::leader_tls! {
    thread_local! {
        static UNSCALED: Cell<bool> = const { Cell::new(false) };
    }
}

pub fn unscaling() -> bool {
    UNSCALED.with(Cell::get) || denying()
}

/// `f` takes no scale from a column, no bound from statistics.
pub fn unscaled<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            UNSCALED.with(|u| u.set(self.0));
        }
    }
    let _r = Restore(UNSCALED.with(|u| u.replace(true)));
    f()
}

/// An Append above plan node `id` may send another arm's rows first: no second run then.
pub fn in_append<'p>(stmt: &'p PlannedStmt<'p>, id: i32) -> bool {
    let mut below = false;
    each_plan_node(stmt, &mut |n| {
        if n.as_append().is_some() {
            let is = |k: Node<'p>| k.as_plan().is_some_and(|p| p.plan_node_id == id);
            each_node(n, &mut |k| below |= is(k));
        }
    });
    below
}
