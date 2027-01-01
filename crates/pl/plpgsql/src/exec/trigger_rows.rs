//! OLD and NEW of a trigger call: their shape and buffers serve the statement's next call on the same relation.
use core::cell::Cell;
use core::mem::ManuallyDrop;
use std::rc::{Rc, Weak};

use memledger::charge::{context, Owner};
use types_tuple::TupleDescData;

use super::*;

thread_local! {
    static SPARE: Cell<Option<Box<TriggerRows>>> = const { Cell::new(None) };
}

pub(crate) struct TriggerRows {
    // For its address alone: the count keeps that from another descriptor.
    of: Weak<TupleDescData<'static>>,
    owner: Owner,
    pub desc: RecDesc,
    pub generated: Vec<bool>,
    rows: Vec<RecValue>,
    sys: Vec<Rc<RecSysAttrs>>,
    src_desc: Rc<TupleDescData<'static>>,
    // `src_desc`'s home: goes last.
    _ctx: Ctx,
}

/// Declared before the call's estate, whose records share `src_desc`.
pub(crate) struct HeldRows(ManuallyDrop<Box<TriggerRows>>);

impl HeldRows {
    pub fn take(of: &Rc<TupleDescData<'_>>) -> PgResult<HeldRows> {
        let owner = context().0;
        let rows = match SPARE.take() {
            Some(r) if r.owner == owner && core::ptr::addr_eq(r.of.as_ptr(), Rc::as_ptr(of)) => r,
            _ => Box::new(TriggerRows::new(of, owner)?),
        };
        Ok(HeldRows(ManuallyDrop::new(rows)))
    }
}

impl core::ops::Deref for HeldRows {
    type Target = TriggerRows;
    fn deref(&self) -> &TriggerRows {
        &self.0
    }
}

impl core::ops::DerefMut for HeldRows {
    fn deref_mut(&mut self) -> &mut TriggerRows {
        &mut self.0
    }
}

impl Drop for HeldRows {
    fn drop(&mut self) {
        // SAFETY: taken once, here.
        let rows = unsafe { ManuallyDrop::take(&mut self.0) };
        let _ = SPARE.try_with(|s| s.set(Some(rows)));
    }
}

pub(super) fn release() {
    SPARE.take();
}

impl TriggerRows {
    fn new(of: &Rc<TupleDescData<'_>>, owner: Owner) -> PgResult<TriggerRows> {
        let ctx = Ctx::new_start_small("PLpgSQL trigger rows");
        let src_desc = Rc::new(tupdesc::CreateTupleDescCopy(ctx.mcx(), of)?);
        let mut generated = ::mcx::std_vec_with_capacity("plpgsql", of.attrs.len())?;
        generated.extend(of.attrs.iter().map(|a| a.attgenerated == b's' as i8));
        Ok(TriggerRows {
            // SAFETY: a lifetime only; it is never upgraded.
            of: unsafe {
                core::mem::transmute::<Weak<TupleDescData<'_>>, Weak<TupleDescData<'static>>>(
                    Rc::downgrade(of),
                )
            },
            owner,
            desc: RecDesc::from_tupdesc(of)?,
            generated,
            rows: ::mcx::std_vec_with_capacity("plpgsql", 2)?,
            sys: ::mcx::std_vec_with_capacity("plpgsql", 2)?,
            src_desc,
            _ctx: ctx,
        })
    }

    pub fn row(&mut self) -> PgResult<RecValue> {
        if let Some(rv) = self.rows.pop() {
            return Ok(rv);
        }
        let natts = self.desc.types.len();
        Ok(RecValue {
            desc: self.desc.clone(),
            values: ::mcx::std_vec_from_elem("plpgsql", Datum::null(), natts)?,
            nulls: ::mcx::std_vec_from_elem("plpgsql", true, natts)?,
            src_desc: Some(self.src_desc.clone()),
            empty: true,
            sys: None,
            fvalue_valid: false,
            owned: ::mcx::std_vec_from_elem("plpgsql", false, natts)?,
        })
    }

    /// `rv` holds the trigger's tuple `t`: its fields point into it, which lives as long as the call.
    pub fn bind(
        &mut self,
        rv: &mut RecValue,
        t: &types_tuple::HeapTupleData<'_>,
        of: &TupleDescData<'_>,
    ) {
        types_tuple::heap_deform_tuple(t, of, &mut rv.values, &mut rv.nulls);
        let mut sys = RecSysAttrs::from_tuple(t);
        sys.trigger_tuple = Some(core::ptr::from_ref(t) as usize);
        let mut at = self.sys.pop();
        match at.as_mut().and_then(Rc::get_mut) {
            Some(s) => *s = sys,
            None => at = Some(Rc::new(sys)),
        }
        rv.sys = at;
        rv.fvalue_valid = true;
        rv.empty = false;
    }

    /// Whether a record is of the relation's own shape, with no column to leave out.
    pub fn is_whole(&self, rv: &RecValue) -> bool {
        rv.desc.id == self.desc.id && !self.desc.dropped.contains(&true)
    }

    /// The records of a call that is over, with the one it returned.
    pub fn keep_of(&mut self, estate: &mut Estate<'_>, returned: Option<RecValue>) {
        for v in [estate.func.new_varno, estate.func.old_varno] {
            if let Some(rv) = estate.take_rec(v) {
                self.keep(rv);
            }
        }
        if let Some(rv) = returned {
            self.keep(rv);
        }
    }

    fn keep(&mut self, mut rv: RecValue) {
        if rv.desc.id != self.desc.id || self.rows.len() == 2 {
            return;
        }
        if let Some(sys) = rv.sys.take().filter(|_| self.sys.len() < 2) {
            self.sys.push(sys);
        }
        rv.values.fill(Datum::null());
        rv.nulls.fill(true);
        rv.owned.fill(false);
        rv.empty = true;
        rv.fvalue_valid = false;
        // a blessed copy would lie in the call's own memory
        if !rv
            .src_desc
            .as_ref()
            .is_some_and(|d| Rc::ptr_eq(d, &self.src_desc))
        {
            rv.src_desc = Some(self.src_desc.clone());
        }
        self.rows.push(rv);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relation(mcx: Mcx<'static>, columns: i16) -> Rc<TupleDescData<'static>> {
        let mut td = tupdesc::CreateTemplateTupleDesc(mcx, columns as i32).unwrap();
        for i in 1..=columns {
            tupdesc::TupleDescInitEntry(&mut td, i, Some("c"), 23, -1, 0).unwrap();
        }
        Rc::new(td)
    }

    #[test]
    fn a_kept_record_comes_back_empty_and_only_to_its_relation() {
        cfi_tests::install_type_seams();
        let home = Ctx::new("relations");
        let (one, two) = (relation(home.mcx(), 1), relation(home.mcx(), 2));
        let tuple = heaptuple::heap_form_tuple(home.mcx(), &one, &[Datum::from_i32(7)], &[false]);
        let tuple = tuple.unwrap();

        let mut rows = HeldRows::take(&one).unwrap();
        let mut rv = rows.row().unwrap();
        rows.bind(&mut rv, &tuple, &one);
        assert_eq!(
            (rv.values[0].as_i32(), rv.nulls[0], rv.empty),
            (7, false, false)
        );
        assert!(rv.original_trigger_tuple(&one).is_some() && rows.is_whole(&rv));
        rv.owned[0] = true;
        let (shape, at) = (rv.desc.id, rv.values.as_ptr());
        rows.keep(rv);
        drop(rows);

        let mut rows = HeldRows::take(&one).unwrap();
        let rv = rows.row().unwrap();
        assert_eq!((rv.desc.id, rv.values.as_ptr()), (shape, at));
        assert!(rv.empty && rv.nulls[0] && !rv.owned[0] && !rv.fvalue_valid && rv.sys.is_none());
        let other = HeldRows::take(&two).unwrap().row().unwrap();
        assert_eq!(other.values.len(), 2);
        assert!(!rows.is_whole(&other));
        rows.keep(other);
        assert_eq!(rows.row().unwrap().values.len(), 1);
    }
}
