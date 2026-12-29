use std::cell::Cell;
use std::sync::Once;

use cache_syscache::cacheinfo::CASTSOURCETARGET;
use types_core::catalog::NUMERICOID;
use types_rel::AccessShareLock;
use types_scan::scankey::{BTEqualStrategyNumber, ScanKeyData};

use super::*;

thread_local! {
    static KNOWN: Cell<Option<bool>> = const { Cell::new(None) };
}

fn forget(_arg: Datum, _cacheid: i32, _hash: u32) {
    KNOWN.set(None);
}

/// Whether a `numeric(p, s)` column may hold a value of another scale: a user's cast function that takes the typmod is
/// trusted to apply it (parse_coerce.c), every other road to a column applies it.
pub fn other_scales(mcx: Mcx<'_>) -> PgResult<bool> {
    if let Some(known) = KNOWN.get() {
        return Ok(known);
    }
    static REUSE: Once = Once::new();
    REUSE.call_once(|| mcx::register_thread_reuse_hook(|| KNOWN.set(None)));
    inval::invalidate::CacheRegisterSyscacheCallback(CASTSOURCETARGET, forget, Datum::null())?;
    let rel = table::table_open(mcx, CastRelationId, AccessShareLock)?;
    let mut key = ScanKeyData::empty();
    key.sk_attno = 3; // casttarget
    key.sk_strategy = BTEqualStrategyNumber;
    key.sk_func = fmgr_seams::fmgr_info::call(types_core::fmgr::F_OIDEQ)?;
    key.sk_argument = Datum::from_oid(NUMERICOID);
    let mut found = false;
    let mut scan = genam::systable_beginscan(mcx, &rel, 0, false, None, &[key])?;
    while let Some(tup) = genam::systable_getnext(mcx, &mut scan)? {
        let mut null = false;
        // SAFETY: castfunc is a fixed NOT NULL column of pg_cast.
        let f = unsafe { types_tuple::heap_getattr(tup, 4, rel.descr(), &mut null) }.as_oid();
        found |= f >= types_core::catalog::FirstNormalObjectId && lsyscache::get_func_nargs(f)? > 1;
    }
    genam::systable_endscan(mcx, scan)?;
    rel.close(AccessShareLock)?;
    KNOWN.set(Some(found));
    Ok(found)
}
