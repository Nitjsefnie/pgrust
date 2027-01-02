//! Arrays in catalog rows, where a superuser can write any shape: a reader asks for its own.
use datum::Datum;
use types_core::Oid;
use types_error::{PgError, PgResult, ERRCODE_NULL_VALUE_NOT_ALLOWED};

use crate::varlena_body_at;

/// An array's bytes behind its length word.
pub(crate) struct CatalogArray(Vec<u8>);

impl CatalogArray {
    pub(crate) fn at(d: Datum) -> CatalogArray {
        CatalogArray(varlena_body_at(d))
    }

    fn int(&self, at: usize) -> usize {
        u32::from_ne_bytes(self.0[at..at + 4].try_into().expect("four bytes")) as usize
    }

    fn ndim(&self) -> usize {
        self.int(0)
    }

    /// 0 without a bitmap of NULLs.
    fn dataoffset(&self) -> usize {
        self.int(4)
    }

    pub(crate) fn len(&self) -> usize {
        match self.ndim() {
            0 => 0,
            n => (0..n).map(|i| self.int(12 + 4 * i)).product(),
        }
    }

    /// One dimension of elements `ty`, without NULLs.
    pub(crate) fn is_plain(&self, ty: Oid) -> bool {
        self.ndim() == 1 && self.dataoffset() == 0 && self.int(8) == ty as usize
    }

    pub(crate) fn is_vector(&self) -> bool {
        self.ndim() == 1
    }

    fn is_null(&self, i: usize) -> bool {
        self.dataoffset() != 0 && self.0[12 + 8 * self.ndim() + i / 8] & (1 << (i % 8)) == 0
    }

    fn start(&self) -> usize {
        match self.dataoffset() {
            0 => 12 + 8 * self.ndim(),
            at => at - 4,
        }
    }

    /// The elements of `N` bytes, whatever the array's shape, as deconstruct_array reads them for a caller without NULLs.
    pub(crate) fn fixed<const N: usize>(&self) -> PgResult<Vec<[u8; N]>> {
        let n = self.len();
        if (0..n).any(|i| self.is_null(i)) {
            return Err(null_element());
        }
        let data = &self.0[self.start()..][..n * N];
        Ok(data
            .chunks_exact(N)
            .map(|c| c.try_into().expect("N bytes"))
            .collect())
    }

    /// The elements of a text array, whatever its shape.
    pub(crate) fn texts(&self) -> Vec<Option<String>> {
        let (b, mut at) = (&self.0, self.start());
        let text = |i| {
            if self.is_null(i) {
                return None;
            }
            // a zero byte is padding before a header of four bytes
            if b[at] == 0 {
                at = at.next_multiple_of(4);
            }
            let (header, size) = match b[at] {
                h if h & 1 != 0 => (1, usize::from(h >> 1)),
                _ => (4, self.int(at) >> 2),
            };
            let s = core::str::from_utf8(&b[at + header..at + size])
                .expect("text in the server's encoding");
            at += size;
            Some(s.to_string())
        };
        (0..self.len()).map(text).collect()
    }

    pub(crate) fn strings(&self) -> PgResult<Vec<String>> {
        self.texts()
            .into_iter()
            .map(|t| t.ok_or_else(null_element))
            .collect()
    }
}

#[cold]
fn null_element() -> Box<PgError> {
    let e = PgError::error("null array element not allowed in this context");
    Box::new(e.with_sqlstate(ERRCODE_NULL_VALUE_NOT_ALLOWED))
}

pub(crate) fn i16_array_at(d: Datum) -> PgResult<Vec<i16>> {
    Ok(CatalogArray::at(d)
        .fixed()?
        .into_iter()
        .map(i16::from_ne_bytes)
        .collect())
}

pub(crate) fn oid_array_at(d: Datum) -> PgResult<Vec<Oid>> {
    Ok(CatalogArray::at(d)
        .fixed()?
        .into_iter()
        .map(Oid::from_ne_bytes)
        .collect())
}

pub(crate) fn text_array_at(d: Datum) -> PgResult<Vec<String>> {
    CatalogArray::at(d).strings()
}

#[cfg(test)]
#[path = "catalog_array_tests.rs"]
mod tests;
