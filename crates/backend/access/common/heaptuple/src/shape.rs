//! Row shapes: which layout a composite datum was formed with (CVE-2026-6460). DDL can change a
//! named rowtype while a variable, a cursor or an array still holds a datum of it; read with the
//! new descriptor such a datum gives a number as a pointer. PostgreSQL 18.7 stamps each datum with
//! an attribute version kept in pg_attribute. Every backend is a thread of this process and a stored
//! column of the type forbids the ALTER, so here no catalog changes: the stamp is a hash of the
//! columns' types, the process remembers the shapes behind the stamps, and a reader compares columns.
extern crate std;

use alloc::boxed::Box;
use alloc::collections::{btree_map::Entry, BTreeMap, BTreeSet};
use alloc::vec::Vec;
use core::cell::RefCell;
use std::sync::RwLock;

use ::types_core::catalog::RECORDOID;
use ::types_core::Oid;
use ::types_error::{PgError, PgResult, SqlState};
use ::types_tuple::itemptr::{
    ItemPointerGetBlockNumberNoCheck, ItemPointerGetOffsetNumberNoCheck, ItemPointerSet,
    ItemPointerSetInvalid,
};
use ::types_tuple::{
    heap_attisnull, FormData_pg_attribute, HeapTupleData, HeapTupleHeaderData, TupleDescData,
};

pub const ERRCODE_DATUM_VERSION_MISMATCH: SqlState = ::types_error::make_sqlstate(*b"22P07");

// A stamp is a t_ctid no table row has: these offsets are above every page's and below the special
// ones (18.7's own version mark is 0xfffc). The block number is the hash's low half.
const OFFSETS: core::ops::Range<u16> = 0x8000..0xff00;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Col {
    typid: Oid,
    len: i16,
    align: i8,
    dropped: bool,
}

impl Col {
    fn of(a: &FormData_pg_attribute) -> Col {
        Col { typid: a.atttypid, len: a.attlen, align: a.attalign, dropped: a.attisdropped }
    }

    // A dropped column keeps its width and alignment, not its type.
    fn same_storage(&self, other: &Col) -> bool {
        self.len == other.len && self.align == other.align
    }
}

/// The shapes behind the stamps this process wrote (a list: two shapes can share a hash).
static FORMED: RwLock<Formed> = RwLock::new(Formed { shapes: BTreeMap::new(), bytes: 0 });

struct Formed {
    /// An empty list: a stamp whose columns were not kept, readable by its own shape alone.
    shapes: BTreeMap<u64, Vec<Box<[Col]>>>,
    bytes: usize,
}

/// The columns kept in `FORMED`: a role can make rowtypes of 1600 columns without end.
const FORMED_BYTES: usize = 32 << 20;

/// The `(rowtype, stamp of all its columns)`s an ALTER COLUMN TYPE of this process made, with the first
/// column whose type any ALTER changed: a datum that reaches it and has no stamp we know was formed before.
static ALTERED: RwLock<BTreeMap<(Oid, u64), u16>> = RwLock::new(BTreeMap::new());

std::thread_local! {
    /// The stamps this thread has seen in `FORMED`.
    static SEEN: RefCell<BTreeSet<u64>> = const { RefCell::new(BTreeSet::new()) };
}

fn step(h: u64, c: Col) -> u64 {
    let w = c.typid as u64 | (c.len as u16 as u64) << 32 | (c.align as u8 as u64) << 48 | (c.dropped as u64) << 56;
    let h = (h ^ w).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    h ^ h >> 32
}

fn finish(h: u64) -> u64 {
    h % ((OFFSETS.end - OFFSETS.start) as u64 * (1 << 32))
}

fn stamp(cols: impl Iterator<Item = Col>) -> u64 {
    finish(cols.fold(0, step))
}

fn columns<'a>(desc: &'a TupleDescData<'_>, n: usize) -> impl Iterator<Item = Col> + 'a {
    desc.attrs.iter().take(n).map(Col::of)
}

fn named(desc: &TupleDescData<'_>) -> bool {
    desc.tdtypeid != RECORDOID && desc.tdtypeid != 0
}

fn stamp_of(td: &HeapTupleHeaderData) -> Option<u64> {
    let offset = ItemPointerGetOffsetNumberNoCheck(&td.t_ctid);
    OFFSETS.contains(&offset).then(|| {
        ((offset - OFFSETS.start) as u64) << 32 | ItemPointerGetBlockNumberNoCheck(&td.t_ctid) as u64
    })
}

/// Marks `td`, whose columns were laid out by `desc`, with its shape; a stamp it has already stays.
pub fn stamp_row_shape(td: &mut HeapTupleHeaderData, desc: &TupleDescData<'_>) {
    if stamp_of(td).is_some() {
        return;
    }
    let n = (td.natts() as usize).min(desc.natts as usize);
    if n == 0 || !named(desc) {
        ItemPointerSetInvalid(&mut td.t_ctid);
        return;
    }
    let s = stamp(columns(desc, n));
    if !SEEN.with(|c| c.borrow().contains(&s)) {
        let cols: Box<[Col]> = columns(desc, n).collect();
        let mut formed = FORMED.write().unwrap_or_else(|e| e.into_inner());
        let Formed { shapes, bytes } = &mut *formed;
        let room = *bytes < FORMED_BYTES;
        match shapes.entry(s) {
            Entry::Occupied(e) if e.get().is_empty() || e.get().contains(&cols) => {}
            Entry::Occupied(mut e) if !room => e.get_mut().clear(),
            e => {
                let list = e.or_default();
                if room {
                    *bytes += size_of_val(&*cols);
                    list.push(cols);
                }
            }
        }
        drop(formed);
        SEEN.with(|c| c.borrow_mut().insert(s));
    }
    ItemPointerSet(&mut td.t_ctid, s as u32, OFFSETS.start + (s >> 32) as u16);
}

/// 18.7's `heap_datum_check`: an error unless the composite datum `tup` can be read by `desc`.
pub fn check_row_shape(tup: &HeapTupleData<'_>, desc: &TupleDescData<'_>) -> PgResult<()> {
    let td = tup.t_data();
    let natts = td.natts() as usize;
    let n = natts.min(desc.natts as usize);
    if n == 0 || !named(desc) {
        return Ok(());
    }
    let (got, want) = (stamp_of(td), stamp(columns(desc, n)));
    if natts == n && got == Some(want) {
        return Ok(());
    }
    check_slow(tup, desc, n, got, want)
}

#[cold]
#[inline(never)]
fn check_slow(tup: &HeapTupleData<'_>, desc: &TupleDescData<'_>, n: usize, got: Option<u64>, want: u64) -> PgResult<()> {
    let formed = FORMED.read().unwrap_or_else(|e| e.into_inner());
    let readable = match got.and_then(|s| formed.shapes.get(&s)) {
        Some(shapes) => !shapes.is_empty() && shapes.iter().all(|cols| {
            columns(desc, n).zip(cols.iter()).enumerate().all(|(i, (now, then))| {
                now == *then
                    || (now.same_storage(then) && (now.dropped || then.dropped && heap_attisnull(tup, i as i32 + 1, None)))
            })
        }),
        // from a table (stored before this process, or by another server) or never stamped
        None => {
            let key = (desc.tdtypeid, stamp(columns(desc, desc.natts as usize)));
            ALTERED.read().unwrap_or_else(|e| e.into_inner()).get(&key).is_none_or(|&first| n <= first as usize)
        }
    };
    if readable {
        return Ok(());
    }
    Err(Box::new(
        PgError::error("row type of datum tuple was altered after the datum's creation")
            .with_sqlstate(ERRCODE_DATUM_VERSION_MISMATCH),
    ))
}

/// ALTER TABLE or ALTER TYPE turned a rowtype's descriptor `old` into `new`: marks what a changed
/// column type made of it, and keeps that marked past a DROP COLUMN.
pub fn note_altered_rowtype(old: &TupleDescData<'_>, new: &TupleDescData<'_>) {
    if !named(new) {
        return;
    }
    let stamp_of_all = |d: &TupleDescData<'_>| (new.tdtypeid, stamp(columns(d, d.natts as usize)));
    let changed = columns(old, old.natts as usize)
        .zip(columns(new, new.natts as usize))
        .position(|(then, now)| now != then && !now.dropped);
    let mut altered = ALTERED.write().unwrap_or_else(|e| e.into_inner());
    let before = altered.get(&stamp_of_all(old)).copied();
    let Some(first) = changed.map(|i| i as u16).into_iter().chain(before).min() else { return };
    altered.entry(stamp_of_all(new)).and_modify(|f| *f = first.min(*f)).or_insert(first);
}
