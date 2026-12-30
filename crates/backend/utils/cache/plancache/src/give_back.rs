use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

use super::{ctx_mcx, ctx_ref, leak_ctx, reclaim_ctx, Mcx, MemoryContext, PgResult};

/// `run`'s result; where a refused memory request unwinds out of it, `give_back` runs first: what C's resource owners
/// and context tree release at the abort is held here by nothing else.
pub fn or_give_back<T>(run: impl FnOnce() -> T, give_back: impl FnOnce()) -> T {
    // unwind-ok: resumed below; a drop guard would free mid-unwind, where a refusal aborts
    catch_unwind(AssertUnwindSafe(run)).unwrap_or_else(|payload| {
        give_back();
        resume_unwind(payload)
    })
}

// C copyObjects a finished query or plan tree into a fresh context; analysis
// here runs in the query arena, and arenas grow by doubling blocks, so a large
// arena is recopied into a context sized to its tree.
const COMPACT_MIN_BYTES: usize = 64 * 1024;

pub(super) fn compact_into<T>(
    old: *mut MemoryContext,
    name: &'static str,
    copy: impl Fn(Mcx<'static>) -> PgResult<T>,
) -> PgResult<Option<(*mut MemoryContext, T)>> {
    let footprint = ctx_ref(old).stats().arena_footprint;
    if footprint < COMPACT_MIN_BYTES {
        return Ok(None);
    }
    let probe = leak_ctx(name);
    let measured = or_give_back(|| copy(ctx_mcx(probe)), || reclaim_ctx(probe)).map(|first| {
        let st = ctx_ref(probe).stats();
        let used = st.arena_footprint.saturating_sub(st.free_bytes);
        drop(first);
        used
    });
    reclaim_ctx(probe);
    let used = measured?;
    if used.saturating_mul(5) / 4 >= footprint {
        return Ok(None);
    }
    let exact = Box::into_raw(Box::new(MemoryContext::new_sized(
        name,
        used + used / 8 + 2048,
    )));
    match or_give_back(|| copy(ctx_mcx(exact)), || reclaim_ctx(exact)) {
        Ok(v) => Ok(Some((exact, v))),
        Err(e) => {
            reclaim_ctx(exact);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_an_unwind_leaves_is_given_back_before_it_goes_on() {
        let given = core::cell::Cell::new(0);
        let give = || given.set(given.get() + 1);
        assert_eq!(or_give_back(|| 7, give), 7);
        assert_eq!(given.get(), 0, "a result keeps it");
        let unwound = catch_unwind(AssertUnwindSafe(|| {
            or_give_back(|| resume_unwind(Box::new(5)), give)
        }));
        assert_eq!(
            (
                given.get(),
                *unwound.unwrap_err().downcast::<i32>().unwrap()
            ),
            (1, 5)
        );
    }
}
