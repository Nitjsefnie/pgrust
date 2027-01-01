use crate::HeapTupleHeaderData;
use ::types_core::catalog::RECORDOID;

impl HeapTupleHeaderData {
    /// -1 of a named rowtype
    #[inline]
    pub fn typmod(&self) -> i32 {
        if self.type_id() == RECORDOID {
            self.raw_typmod()
        } else {
            -1
        }
    }

    #[inline]
    pub fn raw_typmod(&self) -> i32 {
        // SAFETY: any i32
        unsafe { self.t_choice.t_datum.datum_typmod }
    }

    #[inline]
    pub fn set_typmod(&mut self, typmod: i32) {
        self.t_choice.t_datum.datum_typmod = typmod;
    }
}
