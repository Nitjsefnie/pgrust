//! An error met while hosts unbind.
use std::cell::Cell;

use types_error::{PgError, PgResult};

thread_local! {
    static LATE: Cell<Option<Box<PgError>>> = const { Cell::new(None) };
}

/// A host's unbind ended with `r`: a scan's end waits for the pages read ahead, one of which may be damaged.
pub(crate) fn unbound(r: PgResult<()>) {
    if let Err(e) = r {
        LATE.with(|p| p.set(Some(p.take().unwrap_or(e))));
    }
}

/// Raised by a statement whose run had no error.
pub fn take_late() -> Option<Box<PgError>> {
    LATE.with(Cell::take)
}

pub(crate) fn put_back(outer: Option<Box<PgError>>) {
    LATE.with(|p| p.set(outer));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_error_of_a_teardown_waits_for_its_own_statement() {
        let met = |what: &'static str| unbound(Err(crate::pg_err(what)));
        let taken = || take_late().map(|e| e.message().to_owned());
        unbound(Ok(()));
        assert_eq!(taken(), None);
        met("outer");
        {
            let _nested = crate::StashScope::enter();
            assert_eq!(
                taken(),
                None,
                "the outer statement's is not the nested one's"
            );
            met("first");
            met("second");
            assert_eq!(taken().as_deref(), Some("first"));
            met("left behind");
        }
        assert_eq!(taken().as_deref(), Some("outer"));
        assert_eq!(taken(), None);
    }
}
