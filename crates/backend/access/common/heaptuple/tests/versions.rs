use core::cell::Cell;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use datum::Datum;
use guc_tables::backing::set_composite_type_mismatch;
use guc_tables::consts::{MISMATCH_DISABLED, MISMATCH_ERROR, MISMATCH_WARN};
use heaptuple::*;
use mcx::{Mcx, MemoryContext, PgVec};
use types_tuple::*;

fn attr(attlen: i16, attbyval: bool, attalignby: u8) -> CompactAttribute {
    CompactAttribute {
        attcacheoff: Cell::new(-1),
        attlen,
        attbyval,
        attispackable: attlen == -1,
        atthasmissing: false,
        attisdropped: false,
        attgenerated: false,
        attnullability: ATTNULLABLE_UNRESTRICTED,
        attalignby,
    }
}

fn make_desc<'m>(mcx: Mcx<'m>, cols: &[CompactAttribute]) -> TupleDescData<'m> {
    let mut compact: PgVec<CompactAttribute> = PgVec::new_in(mcx);
    let mut attrs: PgVec<FormData_pg_attribute> = PgVec::new_in(mcx);
    for c in cols {
        compact.push(c.clone());
        attrs.push(FormData_pg_attribute::default());
    }
    TupleDescData {
        natts: cols.len() as i32,
        tdtypeid: 2249,
        tdtypmod: -1,
        tdrefcount: -1,
        constr: None,
        compact_attrs: compact,
        attrs,
    }
}

// A rowtype whose catalog keeps PostgreSQL 18.7's attribute versions: a datum carries 18.7's stamp, and only the version
// of its last column is read.
#[test]
fn versioned_rows() {
    use types_tuple::itemptr::{
        ItemPointerGetBlockNumberNoCheck, ItemPointerGetOffsetNumberNoCheck,
    };
    const TYP: u32 = 700_101;
    let ctx = MemoryContext::new("version");
    let mcx = ctx.mcx();
    let desc = |typ: u32, types: &[u32]| {
        let mut d = make_desc(mcx, &vec![attr(4, true, 4); types.len()]);
        d.tdtypeid = typ;
        for (a, &t) in d.attrs.iter_mut().zip(types) {
            (a.atttypid, a.attlen, a.attalign) = (t, 4, b'i' as i8);
        }
        d
    };
    let form = |d: &TupleDescData<'_>| {
        let n = d.natts as usize;
        heap_form_tuple(mcx, d, &vec![Datum::from_i32(7); n], &vec![false; n]).unwrap()
    };
    let ok = |t: &HeapTuple<'_>, d: &TupleDescData<'_>| check_row_shape(t.as_tuple(), d).is_ok();
    let stamp = |t: &HeapTuple<'_>| {
        let td = t.as_tuple().t_data();
        let at = (
            ItemPointerGetBlockNumberNoCheck(&td.t_ctid),
            ItemPointerGetOffsetNumberNoCheck(&td.t_ctid),
        );
        (
            at,
            td.raw_typmod() as u32,
            td.t_infomask & (HEAP_XMAX_COMMITTED | HEAP_XMAX_INVALID),
        )
    };
    let versioned = HEAP_XMAX_COMMITTED | HEAP_XMAX_INVALID;

    let two = desc(TYP, &[23, 23]);
    assert_eq!(row_version(&two), 0);
    let unversioned = form(&two);
    assert_ne!(stamp(&unversioned).0 .1, 0xfffc);
    let (v1, v2, v3) = (3 << 32 | 0xffff_fff0, 4 << 32 | 1, 5 << 32);
    note_row_versions(TYP, &two.attrs, &[(v1, 0), (v1, 0)]);
    assert_eq!(row_version(&two), v1);
    let t = form(&two);
    assert_eq!(stamp(&t), ((3, 0xfffc), 0xffff_fff0, versioned));
    // readers compare it with a descriptor's: a worker of a parallel plan cannot look the type up again
    assert_eq!(t.as_tuple().t_data().typmod(), two.tdtypmod);
    assert!(ok(&t, &two) && ok(&unversioned, &two));

    // a column added has a version of its own; what was formed before it is read
    let three = desc(TYP, &[23, 23, 23]);
    note_row_versions(TYP, &three.attrs, &[(v1, 0), (v1, 0), (v2, 0)]);
    assert_eq!(stamp(&form(&three)).0, (4, 0xfffc));
    assert!(ok(&t, &three) && ok(&form(&three), &three));
    // a column of another type: the datums that reach it are refused, by the readers after a rollback as well
    let changed = desc(TYP, &[23, 26, 23]);
    note_row_versions(TYP, &changed.attrs, &[(v1, 0), (v3, 0), (v3, 0)]);
    let e = check_row_shape(t.as_tuple(), &changed).unwrap_err();
    assert_eq!(e.sqlstate(), ERRCODE_DATUM_VERSION_MISMATCH);
    // composite_type_mismatch: a warning, or nothing at all
    static WARNED: AtomicU32 = AtomicU32::new(0);
    elog_seams::ereport::set(|e| {
        assert_eq!(
            (e.level(), e.sqlstate()),
            (types_error::WARNING, ERRCODE_DATUM_VERSION_MISMATCH)
        );
        WARNED.fetch_add(1, Relaxed);
        Ok(())
    });
    for (setting, warned) in [(MISMATCH_WARN, 1), (MISMATCH_DISABLED, 1)] {
        set_composite_type_mismatch(setting);
        assert!(ok(&t, &changed) && WARNED.load(Relaxed) == warned);
    }
    set_composite_type_mismatch(MISMATCH_ERROR);
    assert!(ok(&form(&desc(TYP, &[23])), &changed) && ok(&form(&changed), &changed));
    assert!(!ok(&form(&changed), &three));

    // a stored datum of a version nobody here knows is refused, whatever its columns
    let mut lost = form(&two);
    lost.as_tuple_mut().t_data_mut().set_typmod(77);
    assert!(!ok(&lost, &two));
    // as a row of a type without versions it has the stamp of its shape again
    let other = desc(TYP + 1, &[23, 23]);
    let mut moved = form(&two);
    label_row(moved.as_tuple_mut().t_data_mut(), &other);
    let ((_, offset), typmod, mask) = stamp(&moved);
    assert!((0x8000..0xff00).contains(&offset) && typmod == u32::MAX && mask != versioned);
    assert!(ok(&moved, &other));
}

// An ALTER that keeps the columns' shape: its version is its own transaction's until it commits, and nobody's after a
// rollback. What a session stored with the version of one rolled back no server could read again.
#[test]
fn an_open_alters_version_is_its_own() {
    const TYP: u32 = 700_201;
    const RUNNING: u32 = 0;
    const COMMITTED: u32 = 1;
    const ABORTED: u32 = 2;
    static STATE: [AtomicU32; 4] = [const { AtomicU32::new(RUNNING) }; 4];
    static CURRENT: AtomicU32 = AtomicU32::new(0);
    xact_seams::transaction_id_is_current_transaction_id::set(|xid| CURRENT.load(Relaxed) == xid);
    procarray_seams::transaction_id_is_in_progress::set(|xid| {
        Ok(STATE[xid as usize - 10].load(Relaxed) == RUNNING)
    });
    transam_seams::transaction_id_did_commit::set(|xid| {
        Ok(STATE[xid as usize - 10].load(Relaxed) == COMMITTED)
    });
    let ctx = MemoryContext::new("open");
    let mut d = make_desc(ctx.mcx(), &[attr(4, true, 4)]);
    d.tdtypeid = TYP;
    (d.attrs[0].atttypid, d.attrs[0].attlen, d.attrs[0].attalign) = (23, 4, b'i' as i8);

    note_row_versions(TYP, &d.attrs, &[(5, 0)]);
    CURRENT.store(10, Relaxed);
    note_row_versions(TYP, &d.attrs, &[(6, 10)]);
    assert_eq!(row_version(&d), 6, "the transaction that altered it");
    CURRENT.store(0, Relaxed);
    assert_eq!(row_version(&d), 5, "another one meanwhile");
    STATE[0].store(ABORTED, Relaxed);
    assert_eq!(row_version(&d), 5, "after the rollback");
    // a subtransaction rolled back inside
    CURRENT.store(11, Relaxed);
    note_row_versions(TYP, &d.attrs, &[(7, 11)]);
    note_row_versions(TYP, &d.attrs, &[(8, 12)]);
    STATE[2].store(ABORTED, Relaxed);
    assert_eq!(row_version(&d), 7);
    // committed, and a descriptor from before it noted late
    CURRENT.store(0, Relaxed);
    STATE[1].store(COMMITTED, Relaxed);
    assert_eq!(row_version(&d), 7);
    note_row_versions(TYP, &d.attrs, &[(5, 0)]);
    assert_eq!(row_version(&d), 7);
    CURRENT.store(13, Relaxed);
    note_row_versions(TYP, &d.attrs, &[(9, 13)]);
    CURRENT.store(0, Relaxed);
    note_row_versions(TYP, &d.attrs, &[(9, 0)]);
    assert_eq!(row_version(&d), 9, "read from the catalog after its commit");
}
