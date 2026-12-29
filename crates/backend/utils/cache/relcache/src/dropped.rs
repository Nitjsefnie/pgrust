use core::cell::RefCell;

use datum::Datum;
use mcx::{Mcx, PgVec};
use tupdesc::MissingValue;
use types_core::{Oid, TransactionId};
use types_error::PgResult;
use types_rel::RelationData;

struct Kept {
    rel: Oid,
    attnum: i16,
    value: Option<Datum>,
    image: Option<Box<[u8]>>,
}

thread_local! {
    static KEPT: RefCell<(TransactionId, Vec<Kept>)> = const { RefCell::new((0, Vec::new())) };
}

/// Column `attnum`'s missing value, which transaction `xid` drops. C reads short tuples by the cursor's own descriptor,
/// we by the current one, which keeps the value until `xid` ends.
pub fn keep_missing(xid: TransactionId, rel: &RelationData<'_>, attnum: i16) {
    let i = attnum as usize - 1;
    let att = &rel.rd_att.attrs[i];
    let missing = rel.rd_att.constr.as_ref().and_then(|c| c.missing.get(i));
    KEPT.with_borrow_mut(|k| {
        if k.0 != xid {
            *k = (xid, Vec::new());
        }
        k.1.retain(|c| (c.rel, c.attnum) != (rel.rd_id, attnum));
        let value = missing.filter(|m| m.am_present).map(|m| m.am_value);
        // SAFETY: a present missing value is a live datum of its attribute's type
        let image =
            value.and_then(
                |v| match unsafe { MissingValue::of(v, att.attbyval, att.attlen) } {
                    MissingValue::ByRef(b) => Some(Box::from(b)),
                    MissingValue::ByVal(_) => None,
                },
            );
        k.1.push(Kept {
            rel: rel.rd_id,
            attnum,
            value,
            image,
        });
    });
}

pub type KeptValue<'s> = (Datum, Option<PgVec<'s, u8>>);

/// Whether column `attnum` was, and its value.
pub fn kept_missing<'s>(
    smcx: Mcx<'s>,
    rel: Oid,
    attnum: i16,
) -> PgResult<Option<Option<KeptValue<'s>>>> {
    KEPT.with_borrow(|(xid, kept)| {
        let kept = kept.iter().find(|c| (c.rel, c.attnum) == (rel, attnum));
        let mine = |_: &&Kept| *xid == xact_seams::get_top_transaction_id_if_any::call();
        let Some(c) = kept.filter(mine) else {
            return Ok(None);
        };
        let Some(b) = &c.image else {
            return Ok(Some(c.value.map(|v| (v, None))));
        };
        let mut image = mcx::vec_with_capacity_in(smcx, b.len())?;
        mcx::vec_append_bytes(&mut image, b)?;
        let at = Datum::from_usize(image.as_ptr() as usize);
        Ok(Some(Some((at, Some(image)))))
    })
}
