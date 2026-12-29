use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::rc::Rc;

use types_error::PgResult;

/// A call in flight, counted until it ends or unwinds.
pub(super) struct InFlight(Rc<core::cell::Cell<u32>>);

impl InFlight {
    pub(super) fn of(count: &Rc<core::cell::Cell<u32>>) -> InFlight {
        count.set(count.get() + 1);
        InFlight(Rc::clone(count))
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

pub(super) fn exec_inline(
    func: &super::PlFunction,
    fcinfo: &mut super::FunctionCallInfoBaseData,
    atomic: bool,
) -> PgResult<()> {
    // unwind-ok: resumed below; a drop guard would free mid-unwind, where a refusal aborts
    let result = catch_unwind(AssertUnwindSafe(|| {
        super::plpgsql_exec_function(func, None, fcinfo, atomic)
    }));
    crate::exec::free_function_plans(&func.expr_ids);
    result
        .unwrap_or_else(|payload| resume_unwind(payload))
        .map(|_| ())
}
