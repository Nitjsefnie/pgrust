//! PostgreSQL 18.7's attribute versions (its catalog/README.attver.md): its stamp for a datum of a rowtype it made.
extern crate std;

use alloc::collections::BTreeMap;
use core::cell::Cell;
use core::sync::atomic::{AtomicU64, Ordering};
use pgsync::RwLock;

use ::types_core::Oid;
use ::types_tuple::itemptr::{
    ItemPointerGetBlockNumberNoCheck, ItemPointerGetOffsetNumberNoCheck, ItemPointerSet,
};
use ::types_tuple::{
    FormData_pg_attribute, HeapTupleHeaderData, TupleDescData, HEAP_XMAX_COMMITTED,
    HEAP_XMAX_INVALID,
};

/// `VersionedDatumOffsetNumber`
const VERSIONED: u16 = 0xfffc;
const IS_DATUM: u16 = HEAP_XMAX_COMMITTED | HEAP_XMAX_INVALID;
/// Versions kept of a rowtype.
const KEPT: usize = 1 << 16;

#[derive(Default)]
struct Versions {
    of_shape: BTreeMap<u64, u64>,
    /// The shape of the columns up to this one at this version.
    shapes: BTreeMap<(u64, u16), u64>,
}

static ROWTYPES: RwLock<BTreeMap<(Oid, Oid), Versions>> = RwLock::new(BTreeMap::new());
static CHANGES: AtomicU64 = AtomicU64::new(0);

type Last = (u64, (Oid, Oid), u64, Option<u64>);

std::thread_local! {
    static LAST: Cell<Last> = const { Cell::new((0, (0, 0), 0, None)) };
}

fn rowtype(typid: Oid) -> (Oid, Oid) {
    (init_small::globals::MyDatabaseId(), typid)
}

/// Rowtype `typid`'s columns as they are now, with the version of each (0: none).
pub fn note_row_versions(typid: Oid, attrs: &[FormData_pg_attribute], versions: &[u64]) {
    if versions.iter().all(|&v| v == 0) {
        return;
    }
    let mut all = ROWTYPES.write().unwrap_or_else(|e| e.into_inner());
    let own = all.entry(rowtype(typid)).or_default();
    if own.shapes.len() > KEPT {
        *own = Versions::default();
    }
    let mut changed = false;
    for (n, (shape, &v)) in crate::shape::prefixes(attrs).zip(versions).enumerate() {
        if v != 0 {
            changed |= own.of_shape.insert(shape, v) != Some(v);
            changed |= own.shapes.insert((v, n as u16 + 1), shape) != Some(shape);
        }
    }
    if changed {
        CHANGES.fetch_add(1, Ordering::Release);
    }
}

/// The version of rowtype `typid`'s columns laid out as `shape`.
pub(crate) fn version_of(typid: Oid, shape: u64) -> Option<u64> {
    let at = CHANGES.load(Ordering::Acquire);
    if at == 0 {
        return None;
    }
    let row = rowtype(typid);
    let last = LAST.get();
    if (last.0, last.1, last.2) == (at, row, shape) {
        return last.3;
    }
    let all = ROWTYPES.read().unwrap_or_else(|e| e.into_inner());
    let v = all.get(&row).and_then(|r| r.of_shape.get(&shape).copied());
    LAST.set((at, row, shape, v));
    v
}

/// `TupleDescGetVersion`: the version of a rowtype's last column, 0 where the database keeps none.
pub fn row_version(desc: &TupleDescData<'_>) -> u64 {
    let shape = crate::shape::prefixes(&desc.attrs[..desc.natts as usize]).last();
    shape
        .and_then(|s| version_of(desc.tdtypeid, s))
        .unwrap_or(0)
}

/// `HeapTupleHeaderGetVersion`
pub(crate) fn version(td: &HeapTupleHeaderData) -> Option<u64> {
    (ItemPointerGetOffsetNumberNoCheck(&td.t_ctid) == VERSIONED
        && td.t_infomask & IS_DATUM == IS_DATUM)
        .then(|| {
            (ItemPointerGetBlockNumberNoCheck(&td.t_ctid) as u64) << 32
                | td.raw_typmod() as u32 as u64
        })
}

/// `HeapTupleHeaderSetVersion`
pub(crate) fn set_version(td: &mut HeapTupleHeaderData, v: u64) {
    td.set_typmod(v as i32);
    ItemPointerSet(&mut td.t_ctid, (v >> 32) as u32, VERSIONED);
    td.t_infomask |= IS_DATUM;
}

pub(crate) fn clear_version(td: &mut HeapTupleHeaderData) {
    if version(td).is_some() {
        td.t_infomask &= !IS_DATUM;
    }
}

pub(crate) fn versioned_shape(td: &HeapTupleHeaderData) -> Option<u64> {
    let v = version(td)?;
    let all = ROWTYPES.read().unwrap_or_else(|e| e.into_inner());
    all.get(&rowtype(td.type_id()))?
        .shapes
        .get(&(v, td.natts()))
        .copied()
}
