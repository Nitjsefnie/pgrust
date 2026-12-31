use std::hash::Hash;

use gravity_decompose::catalog::{anonymous_record, arrays::record_array};
use types_nodes::primnodes::Const;

/// A record's typmod is its session's.
pub(super) fn rows(h: &mut super::Fnv128, c: &Const) -> bool {
    let rows = !c.constisnull && (anonymous_record(c.consttype) || record_array(c.consttype));
    if rows {
        typcache::record_registry_serial().hash(h);
    }
    rows
}
