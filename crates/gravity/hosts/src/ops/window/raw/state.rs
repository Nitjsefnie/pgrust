use datum::{Datum, NullableDatum};
use mcx::Mcx;
use types_error::PgResult;

/// A live value copied.
pub(in crate::ops::window) fn datum_copy(mcx: Mcx<'_>, v: Datum, typlen: i16) -> PgResult<Datum> {
    // SAFETY: both are live.
    unsafe { execexpr::agg_datum_copy(mcx, v, typlen) }
}

/// `old`: made here.
pub(in crate::ops::window) fn replace(
    mcx: Mcx<'_>,
    new: NullableDatum,
    old: NullableDatum,
    typlen: i16,
) -> PgResult<Datum> {
    let (nulls, free) = ((new.isnull, old.isnull), true);
    // SAFETY: both are live.
    unsafe {
        execexpr::agg_copy_trans_value(mcx, new.value, nulls.0, old.value, nulls.1, typlen, free)
    }
}
