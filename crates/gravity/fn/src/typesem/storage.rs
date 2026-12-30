//! typesem::storage: a type's storage, pg_type's `typlen`, `typbyval` and `typalign`, read in the type-semantics home
//! (rule C4, the by-value width) for a host that sizes a state word or copies a datum as PostgreSQL's datumCopy does, or
//! deconstructs an array of it.

use core::cell::Cell;

use types_core::Oid;
use types_error::PgResult;

/// A type as a statement's start read it: `(oid, typlen, typbyval, typalign, base type)`.
type Seen = (Oid, i16, bool, i8, Oid);

thread_local! {
    /// The last user types this session's statements read. A cursor's window reads them again at its first fetch, when
    /// its own transaction may have dropped them; a type's storage never changes, and ExecInitWindowAgg read it at the
    /// start. shortcut: past 32 types the oldest goes, a list on the statement when a cursor over more is met.
    static SEEN: Cell<([Seen; 32], usize)> = const { Cell::new(([(0, 0, false, 0, 0); 32], 0)) };
}

fn forget() {
    SEEN.set(([(0, 0, false, 0, 0); 32], 0));
}

fn seen(typid: Oid) -> Option<Seen> {
    SEEN.get()
        .0
        .into_iter()
        .find(|t| t.0 == typid && typid != 0)
}

fn read(typid: Oid) -> PgResult<Seen> {
    let user = typid >= types_core::catalog::FirstNormalObjectId;
    let (len, byval, align) = match lsyscache::get_typlenbyvalalign(typid) {
        Ok(t) => t,
        Err(e) => return if user { seen(typid).ok_or(e) } else { Err(e) },
    };
    let mut t = (typid, len, byval, align, typid);
    if user && seen(typid).is_none_or(|s| (s.1, s.2, s.3) != (len, byval, align)) {
        // a pool thread reads the rows its leader resolved, and no base type: it keeps none
        if let Ok(base) = lsyscache::getBaseType(typid) {
            t.4 = base;
            mcx::register_thread_reuse_hook(forget);
            let (mut all, at) = SEEN.get();
            all[at] = t;
            SEEN.set((all, (at + 1) % all.len()));
        }
    }
    Ok(t)
}

/// `getBaseType`, also of a type dropped since this session's last read of its storage.
pub fn base(typid: Oid) -> PgResult<Oid> {
    lsyscache::getBaseType(typid).or_else(|e| seen(typid).map(|t| t.4).ok_or(e))
}

/// `get_typlenbyval`: the type's `typlen` (bytes; -1 a varlena, -2 a C string) and whether a datum of it is passed by
/// value. A failed catalog read is the error.
pub fn len_byval(typid: Oid) -> PgResult<(i16, bool)> {
    read(typid).map(|t| (t.1, t.2))
}

/// `get_typlenbyvalalign`: `len_byval` and the type's `typalign` (`'c'`, `'s'`, `'i'` or `'d'`), as an array builder
/// reads an element type's storage (arrayfuncs.c `initArrayResultAny`) or an index scan deconstructs a search array
/// (nodeIndexscan.c ExecIndexEvalArrayKeys). A failed catalog read is the error.
pub fn len_byval_align(typid: Oid) -> PgResult<(i16, bool, i8)> {
    read(typid).map(|t| (t.1, t.2, t.3))
}
