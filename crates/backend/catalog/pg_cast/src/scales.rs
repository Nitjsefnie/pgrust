use std::cell::Cell;

use cache_syscache::cacheinfo::CASTSOURCETARGET;
use types_core::catalog::NUMERICOID;
use types_rel::AccessShareLock;

use super::*;

const NUMERICARRAYOID: types_core::Oid = 1231;

thread_local! {
    static KNOWN: Cell<Option<bool>> = const { Cell::new(None) };
}

fn forget(_arg: Datum, _cacheid: i32, _hash: u32) {
    forget_here();
}

fn forget_here() {
    KNOWN.set(None);
}

/// Whether a `numeric(p, s)` column may hold a value of another scale: only a user's cast function that takes the typmod
/// is trusted to apply it (parse_coerce.c), to an array's elements too.
pub fn other_scales(mcx: Mcx<'_>) -> PgResult<bool> {
    // a statement whose locks its transaction holds accepts none, and its snapshot may see what a new cast has stored
    inval::local::AcceptInvalidationMessages()?;
    if let Some(known) = KNOWN.get() {
        return Ok(known);
    }
    mcx::register_thread_reuse_hook(forget_here);
    inval::invalidate::CacheRegisterSyscacheCallback(CASTSOURCETARGET, forget, Datum::null())?;
    let rel = table::table_open(mcx, CastRelationId, AccessShareLock)?;
    let mut found = false;
    let mut scan = genam::systable_beginscan(mcx, &rel, 0, false, None, &[])?;
    while let Some(tup) = genam::systable_getnext(mcx, &mut scan)? {
        let mut null = false;
        // SAFETY: casttarget and castfunc are fixed NOT NULL columns of pg_cast.
        let [to, f] = [3, 4]
            .map(|a| unsafe { types_tuple::heap_getattr(tup, a, rel.descr(), &mut null) }.as_oid());
        let trusted = f >= types_core::catalog::FirstNormalObjectId
            && [NUMERICOID, NUMERICARRAYOID].contains(&to);
        found |= trusted && lsyscache::get_func_nargs(f)? > 1;
    }
    genam::systable_endscan(mcx, scan)?;
    rel.close(AccessShareLock)?;
    KNOWN.set(Some(found));
    Ok(found)
}
