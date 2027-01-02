use alloc::boxed::Box;

use crate::{PgError, PgResult};

/// C's `ErrorSaveContext`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SoftErrorContext {
    details_wanted: bool,
    error_occurred: bool,
    error: Option<PgError>,
}

impl SoftErrorContext {
    pub fn new(details_wanted: bool) -> Self {
        Self {
            details_wanted,
            error_occurred: false,
            error: None,
        }
    }

    pub fn details_wanted(&self) -> bool {
        self.details_wanted
    }

    pub fn error_occurred(&self) -> bool {
        self.error_occurred
    }

    pub fn error(&self) -> Option<&PgError> {
        self.error.as_ref()
    }

    pub fn take_error(&mut self) -> Option<PgError> {
        self.error.take()
    }

    pub fn save(&mut self, error: PgError) {
        self.error_occurred = true;
        self.error = Some(error);
    }

    pub fn mark_error_occurred(&mut self) {
        self.error_occurred = true;
    }

    /// For a skipped COPY row: the context is used again.
    pub fn reset_error_occurred(&mut self) {
        self.error_occurred = false;
        self.error = None;
    }
}

/// C's `ereturn`: the error goes into the context, where there is one, and `errorval` is returned.
#[cold]
pub fn ereturn<T>(
    escontext: Option<&mut SoftErrorContext>,
    errorval: T,
    error: PgError,
) -> PgResult<T> {
    match escontext {
        Some(context) => {
            if context.details_wanted() {
                context.save(error);
            } else {
                context.mark_error_occurred();
            }
            Ok(errorval)
        }
        None => Err(Box::new(error)),
    }
}
