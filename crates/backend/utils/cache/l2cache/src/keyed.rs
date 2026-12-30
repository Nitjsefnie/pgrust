//! Program generations keyed by object and database.

use super::*;

/// C3 S5e: the slots of each of `KeyedGens`' two tables (D4028: two u32 tables, 512 KiB of generations together).
pub const KEYED_SLOTS: usize = 1 << 16;
/// The slots of one memory page (u32), and the OIDs that share it (`KeyedGens`' `BY_OID`).
const OID_RUN: usize = 4096 / 4;
/// C3 S5e: the every-database stripes of `KeyedGens`.
pub const ALL_DB_STRIPES: usize = 1024;

/// C3 S5e: program generations keyed by (object, database): one table hashed over both (`KEYED_SLOTS`), so two objects,
/// or one object in two databases, share a generation only when their keys collide in it, plus one generation per
/// stripe of objects that every database reads (`ALL_DB_STRIPES`: a message of a shared catalog or relation,
/// InvalidOid, and `bump_all`). Before, a relation's was its stripe of 1024 (relid & 1023) in a database bucket, so every
/// 1024th OID the suites' DDL handed out moved the programs over the relation that shared its stripe (Django's suite
/// creates 4555 tables and 3420 indexes; catalogs that introspection reads, pg_class among them, were in the top
/// retirements).
///
/// D4028: TWO such tables of independent mixes, each a 32-bit half of what a reader holds (`gen`: the first table's
/// slot plus stripe in the high half, the second's in the low). A change of a key moves both of its halves; a key read
/// moved only when BOTH halves moved (`keyed_stands`), so a collision retires a reader only when the key collides in both
/// tables. At DDL rates one table was not enough: a Rails run sends about 10^5 row messages into 65536 slots, every
/// slot moved a few times, and the rows nearly every program reads (the builtin types and procs) retired programs at
/// each move of their slot (707 of 2385 stale retirements on the D3888 index part named a TYPEOID row, all builtin).
/// The halves are u32 counters, the same 512 KiB as the one u64 table they replace.
///
/// `BY_OID`: the keys are OIDs, which are handed out in a row, so a run of `OID_RUN` of them shares a memory page of
/// each table: hashed one by one, a few hundred tables' messages had every page of both written. Two OIDs of one run
/// never share a slot of the first table; two of different runs, or one in two databases, meet as rarely as hashed.
#[repr(align(4096))]
pub(super) struct KeyedGens<const BY_OID: bool> {
    flat: [[AtomicU32; KEYED_SLOTS]; 2],
    all_db: [[AtomicU32; ALL_DB_STRIPES]; 2],
}

#[allow(clippy::declare_interior_mutable_const)]
const ZERO32: AtomicU32 = AtomicU32::new(0);
#[allow(clippy::declare_interior_mutable_const, clippy::large_const_arrays)]
const ZERO_SLOTS: [AtomicU32; KEYED_SLOTS] = [ZERO32; KEYED_SLOTS];
#[allow(clippy::declare_interior_mutable_const)]
const ZERO_STRIPES: [AtomicU32; ALL_DB_STRIPES] = [ZERO32; ALL_DB_STRIPES];

/// D4028: the two tables' mixes (odd multipliers; the database mixed in by its own constant per table).
const KEYED_MIX: [(u64, u64); 2] = [
    (0x9E37_79B9_7F4A_7C15, 0xD6E8_FEB8_6659_FD93),
    (0xC2B2_AE3D_27D4_EB4F, 0xFF51_AFD7_ED55_8CCD),
];

impl<const BY_OID: bool> KeyedGens<BY_OID> {
    pub(super) const fn new() -> Self {
        Self {
            flat: [ZERO_SLOTS; 2],
            all_db: [ZERO_STRIPES; 2],
        }
    }

    /// The slot of `key` in database `db` in table `t`, and the stripe of `key` every database reads there.
    #[inline]
    pub(super) fn slots_in(t: usize, key: u64, db: Oid) -> (usize, usize) {
        let (m, dm) = KEYED_MIX[t];
        let mix = |k: u64, bits: u32| (k.wrapping_mul(m) >> (64 - bits)) as usize;
        let dbm = u64::from(db).wrapping_mul(dm);
        let stripe = mix(key, ALL_DB_STRIPES.trailing_zeros());
        if !BY_OID {
            return (mix(key ^ dbm, KEYED_SLOTS.trailing_zeros()), stripe);
        }
        let run = OID_RUN.trailing_zeros();
        let page = mix((key >> run) ^ dbm, KEYED_SLOTS.trailing_zeros() - run);
        let at = if t == 0 {
            (key ^ (dbm >> 32)) as usize % OID_RUN
        } else {
            mix(key ^ dbm, run)
        };
        (page * OID_RUN + at, stripe)
    }

    /// The first table's slot and stripe of `key` in `db` (tests and reports; `slots_in` for either table).
    #[inline]
    pub(super) fn slots(key: u64, db: Oid) -> (usize, usize) {
        Self::slots_in(0, key, db)
    }

    /// Two keys (or one key in two databases) share no slot in either table, and two keys no every-database stripe
    /// (one key's stripe is every database's by design) (tests: reads that must move apart).
    #[cfg(test)]
    pub(super) fn apart(a: u64, da: Oid, b: u64, db: Oid) -> bool {
        (0..2).all(|t| {
            let (x, y) = (Self::slots_in(t, a, da), Self::slots_in(t, b, db));
            x.0 != y.0 && (a == b || x.1 != y.1)
        })
    }

    #[inline]
    fn half(&self, t: usize, key: u64, db: Oid) -> u32 {
        let (slot, stripe) = Self::slots_in(t, key, db);
        self.flat[t][slot]
            .load(Ordering::Acquire)
            .wrapping_add(self.all_db[t][stripe].load(Ordering::Acquire))
    }

    #[inline]
    pub(super) fn gen(&self, key: u64, db: Oid) -> u64 {
        (u64::from(self.half(0, key, db)) << 32) | u64::from(self.half(1, key, db))
    }

    /// Move `key`'s generation in database `db` (InvalidOid: every database's): both halves.
    pub(super) fn bump(&self, key: u64, db: Oid) {
        for t in 0..2 {
            let (slot, stripe) = Self::slots_in(t, key, db);
            let g = if db == InvalidOid {
                &self.all_db[t][stripe]
            } else {
                &self.flat[t][slot]
            };
            g.fetch_add(1, Ordering::SeqCst);
        }
        committed_moved();
    }

    /// Move every key's generation in every database.
    pub(super) fn bump_all(&self) {
        for g in self.all_db.iter().flatten() {
            g.fetch_add(1, Ordering::SeqCst);
        }
        committed_moved();
    }
}

/// D4028: a keyed generation read at `then` stands at `now` (`row_gen`, `prog_gen` of a relation, `stor_gen`): unless
/// BOTH halves moved. A change of the key moves both, so none is missed; a collision in one table moves one.
#[inline]
pub fn keyed_stands(then: u64, now: u64) -> bool {
    then == now || (then >> 32) == (now >> 32) || (then as u32) == (now as u32)
}

/// D4028: the older of two keyed generations of one key, half by half (`Deps` merge: each half only grows).
#[inline]
pub fn keyed_older(a: u64, b: u64) -> u64 {
    ((a >> 32).min(b >> 32) << 32) | u64::from((a as u32).min(b as u32))
}

/// A run of OIDs shares a page of each table and no slot of the first; one OID in two databases meets in neither.
#[cfg(test)]
#[test]
fn neighbouring_oids_share_pages_and_no_slot() {
    type G = KeyedGens<true>;
    let of = |t, oid: Oid, db| G::slots_in(t, u64::from(oid), db).0;
    let (db, oids) = (16_384, 40_000..42_000);
    for t in 0..2 {
        let mut pages: Vec<usize> = oids.clone().map(|o| of(t, o, db) / OID_RUN).collect();
        pages.sort_unstable();
        pages.dedup();
        assert!(pages.len() <= 3, "table {t}: {pages:?}");
    }
    let both = |o: Oid, d| (of(0, o, d), of(1, o, d));
    let distinct: std::collections::HashSet<_> = oids.clone().map(|o| both(o, db)).collect();
    assert_eq!(distinct.len(), oids.len());
    assert!(oids
        .clone()
        .all(|o| (db + 1..db + 9).all(|d| both(o, d) != both(o, db))));
}
