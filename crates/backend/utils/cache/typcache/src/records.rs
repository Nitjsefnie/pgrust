use types_error::PgResult;

use crate::{row_types_equal, with_state};

/// C: assign_record_type_typmod (typcache.c), over [`typcache_seams::SharedRecordRegistry`].
pub fn assign_record_type_typmod(tupdesc: &mut types_tuple::TupleDescData<'_>) -> PgResult<()> {
    debug_assert_eq!(tupdesc.tdtypeid, types_core::catalog::RECORDOID);
    let handle = with_state(|st| std::sync::Arc::clone(&st.record_registry));
    let mut reg = handle.lock().unwrap_or_else(|e| e.into_inner());
    for (i, e) in reg.entries.iter().enumerate() {
        if row_types_equal(tupdesc, &e.attrs) {
            tupdesc.tdtypmod = i as i32;
            return Ok(());
        }
    }
    let attrs: Vec<_> = (0..tupdesc.natts as usize)
        .map(|i| *tupdesc.attr(i))
        .collect();
    let id = with_state(|st| {
        st.tupledesc_id_counter += 1;
        st.tupledesc_id_counter
    });
    tupdesc.tdtypmod = reg.entries.len() as i32;
    reg.entries
        .push(typcache_seams::SharedRecordEntry { attrs, id });
    Ok(())
}

/// This session's registry.
pub fn record_registry_serial() -> u64 {
    let handle = with_state(|st| std::sync::Arc::clone(&st.record_registry));
    let reg = handle.lock().unwrap_or_else(|e| e.into_inner());
    reg.serial
}
