//! A host loop that stopped for the abort bit hands on the error its own interrupt check raised: a cancel's, a
//! lock_timeout's, the memory watchdog's. Any other error raised on the way out is dropped for the stop's.
use std::sync::atomic::AtomicU8;

use types_error::{PgError, SqlState};

fn after_stop(code: SqlState) -> Option<SqlState> {
    let byte = AtomicU8::new(cancelpoll::ABORT_BIT);
    cancelpoll::scoped(&byte, || {
        assert!(cancelpoll::canceled());
        let e = gravity_hosts::stash(Box::new(PgError::error("x".to_string()).with_sqlstate(code)));
        assert!(matches!(e, gravity_driver::Error::Cancelled));
    });
    gravity_hosts::take_error().map(|e| e.sqlstate())
}

#[test]
fn a_stop_keeps_the_error_its_interrupt_check_raised() {
    for code in [types_error::ERRCODE_QUERY_CANCELED, types_error::ERRCODE_LOCK_NOT_AVAILABLE, types_error::ERRCODE_OUT_OF_MEMORY] {
        assert_eq!(after_stop(code), Some(code));
    }
    assert_eq!(after_stop(types_error::ERRCODE_INTERNAL_ERROR), None);
}
