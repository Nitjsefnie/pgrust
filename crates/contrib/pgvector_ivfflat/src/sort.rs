//! A sort of a few columns by the first, over values alone.

use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use mcx::{MemoryContext, PinnedContext};
use tuplesort::{Tuplesort, TUPLESORT_NONE};
use types_core::{InvalidOid, Oid};
use types_error::PgResult;

pub struct RowSort {
    sort: Tuplesort,
    // Holds the sort's row description: dropped after it.
    _context: PinnedContext,
}

impl RowSort {
    /// `less` is the operator of the first column's order, `memory` in KiB.
    pub fn begin(columns: &[(&str, Oid)], less: Oid, memory: i32) -> PgResult<RowSort> {
        let context = PinnedContext::new(MemoryContext::new("ivfflat sort"));
        // SAFETY: only the description inside the sort keeps the handle, and the sort is dropped before the context.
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
