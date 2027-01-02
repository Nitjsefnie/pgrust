use types_error::PgResult;

use super::MEMORY;

/// The elements a search has met: each holds the number of the last search that met it.
#[derive(Default)]
pub struct Visited {
    pub met: Vec<u32>,
    pub search: u32,
}

impl Visited {
    pub fn begin(&mut self, elems: usize) -> PgResult<()> {
        if self.met.len() < elems {
            mcx::std_vec_resize(MEMORY, &mut self.met, elems, 0)?;
        }
        if self.search == u32::MAX {
            self.met.fill(0);
            self.search = 0;
        }
        self.search += 1;
        Ok(())
    }

    pub fn insert(&mut self, e: u32) -> bool {
        core::mem::replace(&mut self.met[e as usize], self.search) != self.search
    }
}
