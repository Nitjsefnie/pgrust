//! Index access methods this server cannot resolve.
use types_core::Oid;
use types_error::{PgError, PgResult, ERRCODE_INTERNAL_ERROR};

use crate::GetIndexAmRoutineByAmId;

/// Whether this server cannot resolve the access method: a data directory can hold indexes of an extension's that is
/// not built in.
pub fn index_am_is_missing(amoid: Oid) -> PgResult<bool> {
    match GetIndexAmRoutineByAmId(amoid, false) {
        Ok(_) => Ok(false),
        Err(e) if e.sqlstate() == ERRCODE_INTERNAL_ERROR => Ok(true),
        Err(e) => Err(e),
    }
}

/// `amcanorder`, false for a missing access method. C fails for one it cannot load; its index's definition is printed
/// without an order here, so that pg_dump can carry the table away.
pub fn canorder_or_missing(amoid: Oid) -> PgResult<bool> {
    Ok(!index_am_is_missing(amoid)?
        && GetIndexAmRoutineByAmId(amoid, false)?
            .expect("noerror=false returned Some")
            .amcanorder())
}

/// `e`, raised for the access method of index `name`, with the way out.
#[cold]
pub fn unavailable(e: Box<PgError>, name: &[u8]) -> Box<PgError> {
    Box::new(e.with_hint(format!(
        "The access method of index \"{}\" is not available in this server. DROP INDEX removes the index and makes its \
         table usable.",
        String::from_utf8_lossy(name)
    )))
}

#[track_caller]
#[cold]
#[inline(never)]
pub(crate) fn am_lookup_failed(amoid: Oid) -> Box<PgError> {
    Box::new(PgError::error(format!(
        "cache lookup failed for access method {amoid}"
    )))
}
