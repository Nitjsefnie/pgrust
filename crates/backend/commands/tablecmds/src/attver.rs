//! 18.7's attribute versions through ALTER.
#![allow(non_snake_case)]

use datum::Datum;
use mcx::{Mcx, PgVec};
use types_core::{AttrNumber, ATTRIBUTE_RELATION_ID};
use types_error::{PgError, PgResult};
use types_rel::{Relation, RowExclusiveLock};

use crate::alter::{int2_key, oid_scankey, update_pg_attribute, AttributeRelidNumIndexId};

const Anum_pg_attribute_attoptions: usize = 23;

/// `GetNextAttributeVersion` and `SetAttributeVersions`, for a rowtype with versions: the columns from `from` on, just
/// added or changed, have a new one.
pub(crate) fn raise_versions<'mcx>(
    mcx: Mcx<'mcx>,
    rel: &Relation<'mcx>,
    from: AttrNumber,
) -> PgResult<()> {
    let old = heaptuple::row_version(rel.descr());
    if old == 0 {
        return Ok(());
    }
    let new = transam_xlog::GetXLogInsertRecPtr();
    if new <= old {
        return Err(Box::new(PgError::error(
            "version of attribute is not increasing",
        )));
    }
    xact::CommandCounterIncrement()?;
    for attnum in from..=from.max(rel.descr().natts as AttrNumber) {
        let options = options_at(mcx, rel, attnum, new)?;
        update_pg_attribute(
            mcx,
            rel.rd_id,
            attnum,
            &[(
                Anum_pg_attribute_attoptions,
                Datum::from_usize(options.as_ptr() as usize),
            )],
        )?;
    }
    xact::CommandCounterIncrement()
}

/// The options of column `attnum` with version `v`.
fn options_at<'mcx>(
    mcx: Mcx<'mcx>,
    rel: &Relation<'mcx>,
    attnum: AttrNumber,
    v: u64,
) -> PgResult<PgVec<'mcx, u8>> {
    let attrel = table::table_open(mcx, ATTRIBUTE_RELATION_ID, RowExclusiveLock)?;
    let keys = [oid_scankey(1, rel.rd_id), int2_key(5, attnum)];
    let mut scan =
        genam::systable_beginscan(mcx, &attrel, AttributeRelidNumIndexId, true, None, &keys)?;
    let tup = genam::systable_getnext(mcx, &mut scan)?
        .ok_or_else(|| crate::cache_lookup_failed_attribute(attnum, rel.rd_id))?;
    let mut none = false;
    // SAFETY: a pg_attribute row under its relation's descriptor.
    let old = unsafe {
        types_tuple::heap_getattr(
            tup,
            Anum_pg_attribute_attoptions as i32,
            attrel.descr(),
            &mut none,
        )
    };
    let old = if none {
        None
    } else {
        Some(reloptions::text_array_image(mcx, old)?)
    };
    genam::systable_endscan(mcx, scan)?;
    attrel.close(RowExclusiveLock)?;
    Ok(reloptions::with_attribute_version(mcx, old.as_deref(), v)?.expect("one option at least"))
}
