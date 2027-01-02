//! PostgreSQL 18.7's attribute versions (its catalog/README.attver.md): its stamp for a datum of a rowtype it made.
extern crate std;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::cell::Cell;
use core::sync::atomic::{AtomicU64, Ordering};
use pgsync::RwLock;

use ::types_core::{InvalidTransactionId, Oid, TransactionId};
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

/// The version a new datum gets. An ALTER that keeps the shape (another length of a varchar) has a version of its own, which
/// is its transaction's alone until that commits, and nobody's after a rollback.
#[derive(Default)]
struct Stamp {
    /// 0: none.
    committed: u64,
    open: Vec<(TransactionId, u64)>,
}

#[derive(Default)]
struct Versions {
    of_shape: BTreeMap<u64, Stamp>,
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

/// Rowtype `typid`'s columns as they are now, with the version of each (0: none) and, where this transaction wrote it, the
/// (sub)transaction that did.
pub fn note_row_versions(
    typid: Oid,
    attrs: &[FormData_pg_attribute],
    versions: &[(u64, TransactionId)],
) {
    if versions.iter().all(|v| v.0 == 0) {
        return;
    }
    let mut all = ROWTYPES.write().unwrap_or_else(|e| e.into_inner());
    let own = all.entry(rowtype(typid)).or_default();
    if own.shapes.len() > KEPT {
        *own = Versions::default();
    }
    let mut changed = false;
    for (n, (shape, &(v, by))) in crate::shape::prefixes(attrs).zip(versions).enumerate() {
        if v != 0 {
            let at = own.of_shape.entry(shape).or_default();
            if by == InvalidTransactionId {
                changed |= at.committed < v || at.open.iter().any(|o| o.1 == v);
                at.committed = at.committed.max(v);
                at.open.retain(|o| o.1 != v);
            } else if at.committed != v && !at.open.contains(&(by, v)) {
                at.open.push((by, v));
                changed = true;
            }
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
    let stamp = all.get(&row).and_then(|r| r.of_shape.get(&shape));
    if let Some(s) = stamp.filter(|s| !s.open.is_empty()) {
        let own = |o: &&(TransactionId, u64)| {
            xact_seams::transaction_id_is_current_transaction_id::call(o.0)
        };
        if let Some(o) = s.open.iter().rev().find(own) {
            return Some(o.1);
        }
        let open = s.open.clone();
        drop(all);
        return settle(row, shape, &open);
    }
    let v = stamp.map(|s| s.committed).filter(|&v| v != 0);
    LAST.set((at, row, shape, v));
    v
}

/// The committed version of `shape`, which has those of `open` whose transactions have ended by now.
#[cold]
fn settle(row: (Oid, Oid), shape: u64, open: &[(TransactionId, u64)]) -> Option<u64> {
    let mut ended = Vec::new();
    for o in open {
        if procarray_seams::transaction_id_is_in_progress::call(o.0).is_ok_and(|running| !running) {
            ended.push((
                *o,
                transam_seams::transaction_id_did_commit::call(o.0).unwrap_or(false),
            ));
        }
    }
    let mut all = ROWTYPES.write().unwrap_or_else(|e| e.into_inner());
    let at = all.get_mut(&row)?.of_shape.get_mut(&shape)?;
    for (o, committed) in ended {
        if committed {
            at.committed = at.committed.max(o.1);
        }
        at.open.retain(|x| *x != o);
        CHANGES.fetch_add(1, Ordering::Release);
    }
    (at.committed != 0).then_some(at.committed)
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
