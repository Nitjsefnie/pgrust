//! A sort of columns by the first.

use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use mcx::{MemoryContext, PinnedContext};
use tuplesort::{SortCoordinate, Tuplesort, TUPLESORT_NONE};
use types_core::{InvalidOid, Oid};
use types_error::PgResult;

pub struct RowSort {
    sort: Tuplesort,
    _context: PinnedContext,
}

impl RowSort {
    /// `less` is the operator of the first column's order, `memory` in KiB.
    pub fn begin(columns: &[(&str, Oid)], less: Oid, memory: i32) -> PgResult<RowSort> {
        let context = PinnedContext::new(MemoryContext::new("ivfflat sort"));
        // SAFETY: the sort alone keeps the handle, and is dropped before the context.
        let mut row =
            tupdesc::CreateTemplateTupleDesc(unsafe { context.handle() }, columns.len() as i32)?;
        for (i, (name, of)) in columns.iter().enumerate() {
            tupdesc::TupleDescInitEntry(&mut row, i as i16 + 1, Some(name), *of, -1, 0)?;
        }
        let sort = Tuplesort::begin_heap(
            Rc::new(row),
            &[1],
            &[less],
            &[InvalidOid],
            &[false],
            memory,
            TUPLESORT_NONE,
        )?;
        Ok(RowSort {
            sort,
            _context: context,
        })
    }

    /// A sort of a parallel build.
    pub fn coordinated(self, coordinate: &SortCoordinate) -> RowSort {
        RowSort {
            sort: self.sort.coordinated(coordinate),
            ..self
        }
    }
}

impl Deref for RowSort {
    type Target = Tuplesort;
    fn deref(&self) -> &Tuplesort {
        &self.sort
    }
}

impl DerefMut for RowSort {
    fn deref_mut(&mut self) -> &mut Tuplesort {
        &mut self.sort
    }
}
