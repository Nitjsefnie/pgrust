//! The attribute versions of PostgreSQL 18.7 that a rowtype's `pg_attribute` rows hold.
use mcx::Mcx;
use types_core::{AttrNumber, InvalidOid, Oid};
use types_error::PgResult;
use types_tuple::{FormData_pg_attribute, HeapTupleData, TupleDescData};

const Anum_pg_attribute_attoptions: i32 = 23;

pub(crate) struct Versions {
    rowtype: Oid,
    of: Vec<(AttrNumber, u64)>,
}

impl Versions {
    pub(crate) fn of(rowtype: Oid) -> Self {
        Versions {
            rowtype,
            of: Vec::new(),
        }
    }

    /// Takes the version of column `attnum`, whose row `tup` is.
    pub(crate) fn read(
        &mut self,
        mcx: Mcx<'_>,
        desc: &TupleDescData<'_>,
        tup: &HeapTupleData<'_>,
        attnum: AttrNumber,
    ) -> PgResult<()> {
        if self.rowtype == InvalidOid {
            return Ok(());
        }
        let (options, none) = crate::getattr(desc, tup, Anum_pg_attribute_attoptions);
        if !none {
            let image = reloptions::text_array_image(mcx, options)?;
            self.of
                .push((attnum, reloptions::attribute_version(mcx, Some(&image))?));
        }
        Ok(())
    }

    pub(crate) fn note(&self, mcx: Mcx<'_>, attrs: &[FormData_pg_attribute]) -> PgResult<()> {
        if !self.of.is_empty() {
            let mut all = mcx::vec_with_capacity_in(mcx, attrs.len())?;
            all.resize(attrs.len(), 0);
            self.of.iter().for_each(|&(n, v)| all[n as usize - 1] = v);
            heaptuple::note_row_versions(self.rowtype, attrs, &all);
        }
        Ok(())
    }
}
