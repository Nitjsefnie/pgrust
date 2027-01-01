//! Row shapes: which layout a composite datum was formed with (CVE-2026-6460). DDL can change a
//! named rowtype while a variable, a cursor or an array still holds a datum of it; read with the
//! new descriptor such a datum gives a number as a pointer. PostgreSQL 18.7 stamps each datum with
//! an attribute version kept in pg_attribute (`version.rs`). Every backend is a thread of this process and a stored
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
use ::types_error::{PgError, PgResult, SqlState, ERROR, WARNING};
use ::types_tuple::itemptr::{
    ItemPointerGetBlockNumberNoCheck, ItemPointerGetOffsetNumberNoCheck, ItemPointerSet,
    ItemPointerSetInvalid,
};
use ::types_tuple::{
    heap_attisnull, FormData_pg_attribute, HeapTupleData, HeapTupleHeaderData, TupleDescData,
};

use crate::version::{clear_version, set_version, version, version_of, versioned_shape};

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
    /// An empty list: a stamp whose columns were not kept, judged by its rowtype's `History`.
    shapes: BTreeMap<u64, Vec<Box<[Col]>>>,
    bytes: usize,
}

/// The columns kept in `FORMED`: a role can make rowtypes of 1600 columns without end.
const FORMED_BYTES: usize = 32 << 20;

/// The `(rowtype, stamp of all its columns)`s an ALTER COLUMN TYPE of this process made, with the first
/// column whose type any ALTER changed: a datum that reaches it and has no stamp we know was formed before.
static ALTERED: RwLock<BTreeMap<(Oid, u64), u16>> = RwLock::new(BTreeMap::new());

/// What this process's ALTERs, rolled back ones too, did to a rowtype: judges the datums whose shape was not kept.
struct History {
    /// The first column that had two types: a datum that reaches it is refused.
    changed: u16,
    /// The columns added, by their type, and those dropped.
    cols: Vec<(u16, Col)>,
}

/// The columns a `History` keeps; the first one past them counts as changed, which costs its own rowtype alone.
const HISTORY_COLS: usize = 64;

static HISTORY: RwLock<BTreeMap<Oid, History>> = RwLock::new(BTreeMap::new());

impl History {
    fn note(&mut self, i: u16, col: Col) {
        let mut known = false;
        for (_, c) in self.cols.iter().filter(|(at, _)| *at == i) {
            if !c.same_storage(&col) || !c.dropped && !col.dropped && c.typid != col.typid {
                self.changed = self.changed.min(i);
                return;
            }
            known |= c.dropped == col.dropped;
        }
        if known {
            return;
        }
        if self.cols.len() < HISTORY_COLS {
            self.cols.push((i, col));
        } else {
            self.changed = self.changed.min(i);
        }
    }

    fn readable(&self, tup: &HeapTupleData<'_>, desc: &TupleDescData<'_>, n: usize) -> bool {
        n <= self.changed as usize
            && self.cols.iter().filter(|(i, c)| c.dropped && (*i as usize) < n).all(|&(i, _)| {
                // its DROP was rolled back: a datum formed in between holds NULL there
                desc.attrs[i as usize].attisdropped || heap_attisnull(tup, i as i32 + 1, None)
            })
    }
}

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

/// The stamp of the first column, of the first two, and so on.
pub(crate) fn prefixes<'a>(attrs: &'a [FormData_pg_attribute]) -> impl Iterator<Item = u64> + 'a {
    attrs.iter().scan(0, |h, a| {
        *h = step(*h, Col::of(a));
        Some(finish(*h))
    })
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

fn shape_of(td: &HeapTupleHeaderData) -> Option<u64> {
    stamp_of(td).or_else(|| versioned_shape(td))
}

/// Makes `td`, laid out by `desc`, a datum of its rowtype: type, typmod and the stamp of its shape, which one that has
/// a stamp keeps.
pub fn label_row(td: &mut HeapTupleHeaderData, desc: &TupleDescData<'_>) {
    let had = shape_of(td);
    if had.is_none() && version(td).is_some() && td.type_id() == desc.tdtypeid {
        return; // a version of the type that is no more: every reader refuses it
    }
    clear_version(td);
    td.set_type_id(desc.tdtypeid);
    td.set_typmod(desc.tdtypmod);
    let n = (td.natts() as usize).min(desc.natts as usize);
    let s = match had {
        Some(s) => s,
        None if n > 0 && named(desc) => keep_shape(desc, n),
        None => return ItemPointerSetInvalid(&mut td.t_ctid),
    };
    match version_of(desc.tdtypeid, s) {
        Some(v) => set_version(td, v),
        None => ItemPointerSet(&mut td.t_ctid, s as u32, OFFSETS.start + (s >> 32) as u16),
    }
}

/// The stamp of `desc`'s first `n` columns, which `FORMED` holds from here on.
fn keep_shape(desc: &TupleDescData<'_>, n: usize) -> u64 {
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
    s
}

/// 18.7's `heap_datum_check`: an error unless the composite datum `tup` can be read by `desc`.
pub fn check_row_shape(tup: &HeapTupleData<'_>, desc: &TupleDescData<'_>) -> PgResult<()> {
    let td = tup.t_data();
    let natts = td.natts() as usize;
    let n = natts.min(desc.natts as usize);
    if n == 0 || !named(desc) {
        return Ok(());
    }
    let want = stamp(columns(desc, n));
    if natts == n {
        let same = match stamp_of(td) {
            Some(got) => got == want,
            None => version(td).is_some_and(|v| td.type_id() == desc.tdtypeid && version_of(desc.tdtypeid, want) == Some(v)),
        };
        if same {
            return Ok(());
        }
    }
    check_slow(tup, desc, n, want)
}

#[cold]
#[inline(never)]
fn check_slow(tup: &HeapTupleData<'_>, desc: &TupleDescData<'_>, n: usize, want: u64) -> PgResult<()> {
    let (td, got) = (tup.t_data(), shape_of(tup.t_data()));
    let formed = FORMED.read().unwrap_or_else(|e| e.into_inner());
    let readable = match got.and_then(|s| formed.shapes.get(&s)) {
        Some(shapes) if shapes.is_empty() => {
            td.type_id() == desc.tdtypeid
                && HISTORY.read().unwrap_or_else(|e| e.into_inner()).get(&desc.tdtypeid).is_none_or(|h| h.readable(tup, desc, n))
        }
        Some(shapes) => shapes.iter().all(|cols| {
            columns(desc, n).zip(cols.iter()).enumerate().all(|(i, (now, then))| {
                now == *then
                    || (now.same_storage(then) && (now.dropped || then.dropped && heap_attisnull(tup, i as i32 + 1, None)))
            })
        }),
        // a version its rowtype had before this process, or never
        None if version(td).is_some() && td.type_id() == desc.tdtypeid && version_of(desc.tdtypeid, want).is_some() => {
            false
        }
        // from a table (stored before this process, or by another server) or never stamped
        None => {
            let key = (desc.tdtypeid, stamp(columns(desc, desc.natts as usize)));
            ALTERED.read().unwrap_or_else(|e| e.into_inner()).get(&key).is_none_or(|&first| n <= first as usize)
        }
    };
    let setting = guc_tables::backing::composite_type_mismatch();
    if readable || setting == guc_tables::consts::MISMATCH_DISABLED {
        return Ok(());
    }
    let level = if setting == guc_tables::consts::MISMATCH_WARN { WARNING } else { ERROR };
    let e = PgError::new(level, "row type of datum tuple was altered after the datum's creation")
        .with_sqlstate(ERRCODE_DATUM_VERSION_MISMATCH);
    if level == WARNING { elog_seams::ereport::call(e) } else { Err(Box::new(e)) }
}

/// ALTER TABLE or ALTER TYPE turned a rowtype's descriptor `old` into `new`: marks what a changed
/// column type made of it, and keeps that marked past a DROP COLUMN.
pub fn note_altered_rowtype(old: &TupleDescData<'_>, new: &TupleDescData<'_>) {
    if !named(new) {
        return;
    }
    {
        let mut history = HISTORY.write().unwrap_or_else(|e| e.into_inner());
        let h = history.entry(new.tdtypeid).or_insert(History { changed: u16::MAX, cols: Vec::new() });
        let mut was = columns(old, old.natts as usize);
        for (i, now) in columns(new, new.natts as usize).enumerate() {
            match was.next() {
                Some(then) if then == now => {}
                Some(then) if !now.dropped || !then.same_storage(&now) => h.changed = h.changed.min(i as u16),
                _ => h.note(i as u16, now),
            }
        }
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
